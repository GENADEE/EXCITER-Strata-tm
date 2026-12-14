//! Виджеты редактора: ручки, кнопки, ползунки, шкалы индикаторов и числовые отсчёты.
//!
//! Всё пишется в параметры через `ParamSetter` и обязательно **одним жестом на перетаскивание**
//! (`begin_set_parameter` на старте, `end_set_parameter` на отпускании). Это не косметика: в
//! MB-Limiter-Strata Cubase 14 на жест «begin+set+end каждый кадр» отвечал так — отдавал наше значение
//! ровно на один блок, а потом возвращал значение до правки (замер 12.11.2026, лог
//! `%TEMP%\mb-limiter-gui.log`).
//!
//! Второй слой — [`crate::live`], тоже перенесённый из той ветки: каждый наш жест паркует значение, и
//! аудио-тракт держит припаркованное, пока хост не подтвердит правку. Поэтому виджет обязан показывать
//! то же значение, что видит аудио-тракт: `shown(live, slot, param)`, а не `param.value()`. Иначе на
//! блоке после щелчка ручка в окне возвращается назад, хотя звук уже поехал, — ровно то дёрганье, ради
//! которого слой и существует.

use crate::live::{LiveEdits, Slot};
use nih_plug::prelude::{BoolParam, FloatParam, IntParam, Param, ParamSetter};
use nih_plug_egui::egui::{
    self, emath, epaint, pos2, vec2, Color32, Response, Sense, Stroke, Ui, Widget,
};

/// Единственный способ изменить параметр вне перетаскивания: полный жест хоста — начало, значение,
/// конец. Так выглядят и клик, и двойной клик, и шаг с клавиатуры.
pub fn set_float(setter: &ParamSetter<'_>, live: &LiveEdits, slot: Slot, param: &FloatParam, value: f32) {
    setter.begin_set_parameter(param);
    write_float(setter, live, slot, param, value);
    setter.end_set_parameter(param);
}

/// Кадр перетаскивания: только `set_parameter`, жест открыт ранее и будет закрыт на отпускании.
///
/// Это не деталь. Один `begin/end` на каждый кадр перетаскивания означает, что хост видит сотню
/// однокадровых жестов в секунду, и Cubase 14 отвечал на это так: ровно один блок держал наше значение,
/// а потом возвращал значение до правки (замер 12.11.2026: `0.987500` 339 блоков, `0.919318` один блок,
/// снова `0.987500` следующие семь). Прежний MB Limit этого бага не знал и оборачивал всё
/// перетаскивание одной парой.
///
/// Значение самого хоста читается *до* отправки изменения, потому что именно с ним `LiveEdits` отличает
/// «хост ещё не ответил» от «хост ответил другим». Читать его после — значит в standalone прочесть
/// обратно собственное изменение: там обёртка применяет значение сразу.
pub fn write_float(setter: &ParamSetter<'_>, live: &LiveEdits, slot: Slot, param: &FloatParam, value: f32) {
    let sent = param.preview_normalized(value);
    let before = param.unmodulated_normalized_value();
    log_edit("float", slot, param.name(), value, sent, before);
    setter.set_parameter(param, value);
    live.park(slot.index(), value, sent, before);
}

pub fn set_int(setter: &ParamSetter<'_>, live: &LiveEdits, slot: Slot, param: &IntParam, value: i32) {
    let sent = param.preview_normalized(value);
    let before = param.unmodulated_normalized_value();
    log_edit("int", slot, param.name(), value as f32, sent, before);
    setter.begin_set_parameter(param);
    setter.set_parameter(param, value);
    setter.end_set_parameter(param);
    live.park(slot.index(), value as f32, sent, before);
}

pub fn set_bool(setter: &ParamSetter<'_>, live: &LiveEdits, slot: Slot, param: &BoolParam, value: bool) {
    let sent = param.preview_normalized(value);
    let before = param.unmodulated_normalized_value();
    log_edit("bool", slot, param.name(), value as u8 as f32, sent, before);
    setter.begin_set_parameter(param);
    setter.set_parameter(param, value);
    setter.end_set_parameter(param);
    live.park(slot.index(), value as u8 as f32, sent, before);
}

/// Временная диагностика (см. [`crate::diag`]): одна строка на жест, чтобы драг в Cubase можно было
/// прочесть рядом со строками `[vst3] in_param_changes` в том же файле.
fn log_edit(kind: &str, slot: Slot, name: &str, plain: f32, sent: f32, before: f32) {
    if crate::diag::on() {
        crate::diag::note(&format!(
            "[gui] set {kind} {name} (slot {}) plain {plain:.6}, sent {sent:.6}, before {before:.6}",
            slot.index()
        ));
    }
}

/// Открыть/закрыть единственный жест, которым разрешено быть перетаскиванию.
pub fn drag_begin(setter: &ParamSetter<'_>, param: &FloatParam) {
    setter.begin_set_parameter(param);
}

pub fn drag_end(setter: &ParamSetter<'_>, param: &FloatParam) {
    setter.end_set_parameter(param);
}

/// Какое значение должен показывать виджет: наше, если оно всё ещё опережает хост.
pub fn shown(live: &LiveEdits, slot: Slot, param: &FloatParam) -> f32 {
    live.plain(slot.index()).unwrap_or_else(|| param.value())
}

pub fn shown_int(live: &LiveEdits, slot: Slot, param: &IntParam) -> i32 {
    live.plain(slot.index())
        .map(|v| v.round() as i32)
        .unwrap_or_else(|| param.value())
}

pub fn shown_flag(live: &LiveEdits, slot: Slot, param: &BoolParam) -> bool {
    live.plain(slot.index())
        .map(|v| v != 0.0)
        .unwrap_or_else(|| param.value())
}

/// Высота ряда ручек — общая, чтобы колонки совпадали.
pub const KNOB_SIZE: f32 = 62.0;

/// Ручка: имя сверху, отформатированное значение снизу. Тянуть вертикально; Shift — в четыре раза
/// тоньше; двойной клик — заводское значение параметра.
pub struct Knob<'a> {
    pub setter: &'a ParamSetter<'a>,
    pub slot: Slot,
    pub live: &'a LiveEdits,
    pub param: &'a FloatParam,
    pub size: f32,
    pub hint: Option<&'a str>,
}

impl<'a> Knob<'a> {
    pub fn new(setter: &'a ParamSetter<'a>, slot: Slot, live: &'a LiveEdits, param: &'a FloatParam) -> Self {
        Self { setter, slot, live, param, size: KNOB_SIZE, hint: None }
    }

    pub fn with_size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }

    /// Подсказка при наведении — короткий перевод ручки на человеческий (см. `PARAMS.md`).
    pub fn with_hint(mut self, hint: &'a str) -> Self {
        self.hint = Some(hint);
        self
    }
}

/// Дуга ручки: 270 градусов с разрывом снизу. В экранных координатах egui угол растёт по часовой,
/// поэтому дуга идёт от 135° (влево-вниз) через верх к 45°.
const SWEEP_START: f32 = 3.0 * std::f32::consts::PI / 4.0;
const SWEEP_SPAN: f32 = 3.0 * std::f32::consts::PI / 2.0;

/// Точки дуги. В egui 0.31 нет фигуры-дуги, а ломаная с шагом 3° на этих размерах читается как
/// плавная дуга.
fn arc_points(center: egui::Pos2, radius: f32, from: f32, to: f32) -> Vec<egui::Pos2> {
    let steps = ((to - from).abs() / (std::f32::consts::PI / 60.0)).ceil() as usize;
    let steps = steps.max(1);
    (0..=steps)
        .map(|i| {
            let a = from + (to - from) * (i as f32 / steps as f32);
            center + vec2(a.cos(), a.sin()) * radius
        })
        .collect()
}

impl Widget for Knob<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let total = vec2(self.size + 10.0, self.size + 34.0);
        let (id, rect) = ui.allocate_space(total);
        let painter = ui.painter();

        // Показываем то же, что видит аудио-тракт, а не то, что лежит в параметре: см. шапку модуля.
        let value = shown(self.live, self.slot, self.param);
        let t = self.param.preview_normalized(value).clamp(0.0, 1.0);

        let center = pos2(rect.center().x, rect.top() + 16.0 + self.size * 0.5);
        let radius = (self.size * 0.5 - 5.0).max(6.0);
        let track = Color32::from_gray(58);
        let fill = Color32::from_gray(205);

        painter.add(epaint::Shape::line(
            arc_points(center, radius, SWEEP_START, SWEEP_START + SWEEP_SPAN),
            Stroke::new(3.0_f32, track),
        ));
        if t > 0.0 {
            painter.add(epaint::Shape::line(
                arc_points(center, radius, SWEEP_START, SWEEP_START + SWEEP_SPAN * t),
                Stroke::new(3.0_f32, fill),
            ));
        }
        let angle = SWEEP_START + SWEEP_SPAN * t;
        painter.line_segment(
            [
                center + vec2(angle.cos(), angle.sin()) * (radius * 0.25),
                center + vec2(angle.cos(), angle.sin()) * (radius * 0.92),
            ],
            Stroke::new(2.0_f32, fill),
        );

        painter.text(
            pos2(rect.center().x, rect.top() + 2.0),
            egui::Align2::CENTER_TOP,
            self.param.name(),
            egui::FontId::proportional(11.0),
            Color32::from_gray(165),
        );
        painter.text(
            pos2(rect.center().x, rect.bottom() - 15.0),
            egui::Align2::CENTER_TOP,
            self.param.normalized_value_to_string(t, true),
            egui::FontId::monospace(12.0),
            Color32::from_gray(225),
        );

        let response = ui.interact(rect, id, Sense::click_and_drag());
        // Один жест на перетаскивание, а не на кадр — см. шапку модуля.
        if response.drag_started() {
            drag_begin(self.setter, self.param);
        }
        if response.dragged() {
            let d = response.drag_delta();
            let fine = if ui.input(|i| i.modifiers.shift) { 0.25 } else { 1.0 };
            let nt = (t + (d.y * -1.0 + d.x * 0.4) * fine * (1.0 / 220.0)).clamp(0.0, 1.0);
            if nt != t {
                write_float(self.setter, self.live, self.slot, self.param, self.param.preview_plain(nt));
            }
        }
        if response.drag_stopped() {
            drag_end(self.setter, self.param);
        }
        if response.double_clicked() {
            set_float(self.setter, self.live, self.slot, self.param, self.param.default_plain_value());
        }
        let base = self.hint.unwrap_or_else(|| self.param.name());
        response.on_hover_text(format!(
            "{base}\nТянуть вверх-вниз, Shift — тоньше, двойной клик — заводское значение."
        ))
    }
}

/// Цвет корпуса шкалы. Заметен на панели: фон панели 26, фон шкалы 14 плюс рамка 60 — иначе шкала
/// выглядит пустой полосой (первый скриншот окна это и показал).
const METER_BG: Color32 = Color32::from_gray(14);
const METER_EDGE: Color32 = Color32::from_gray(62);

/// Вертикальная шкала снизу вверх. `filled` — доля от нижнего края, `tick` — отметка удержания.
pub fn meter(ui: &mut Ui, width: f32, height: f32, filled: f32, tick: Option<f32>, color: Color32) {
    let (_id, rect) = ui.allocate_space(vec2(width, height));
    let painter = ui.painter();
    painter.rect_filled(rect, 2.0_f32, METER_BG);
    painter.rect_stroke(rect, 2.0_f32, Stroke::new(1.0_f32, METER_EDGE), egui::epaint::StrokeKind::Inside);
    let f = filled.clamp(0.0, 1.0);
    if f > 0.0 {
        let body = egui::Rect::from_min_max(
            pos2(rect.left() + 1.0, rect.bottom() - 1.0 - (rect.height() - 2.0) * f),
            pos2(rect.right() - 1.0, rect.bottom() - 1.0),
        );
        painter.rect_filled(body, 1.0_f32, color);
    }
    if let Some(t) = tick {
        let y = rect.bottom() - 1.0 - (rect.height() - 2.0) * t.clamp(0.0, 1.0);
        painter.line_segment(
            [pos2(rect.left() + 1.0, y), pos2(rect.right() - 1.0, y)],
            Stroke::new(1.5_f32, Color32::from_rgb(240, 90, 90)),
        );
    }
}

/// То же, но шкала двусторонняя: ноль посередине, столбик идёт вверх или вниз от нуля. Так рисуются
/// `Vfd` (возбуждение положительное и отрицательное) и наклон с уставкой.
pub fn meter_bipolar(ui: &mut Ui, width: f32, height: f32, value: f32, zero: f32, top: f32, bottom: f32, ticks: &[(f32, Color32)], color: Color32) {
    let (_id, rect) = ui.allocate_space(vec2(width, height));
    let painter = ui.painter();
    painter.rect_filled(rect, 2.0_f32, METER_BG);
    painter.rect_stroke(rect, 2.0_f32, Stroke::new(1.0_f32, METER_EDGE), egui::epaint::StrokeKind::Inside);
    let frac = |v: f32| emath::remap_clamp(v, bottom..=top, 0.0..=1.0);
    let y = |v: f32| rect.bottom() - 1.0 - (rect.height() - 2.0) * frac(v).clamp(0.0, 1.0);
    // Ноль видим всегда: без него двусторонняя шкала нечитабельна.
    painter.line_segment(
        [pos2(rect.left() + 1.0, y(zero)), pos2(rect.right() - 1.0, y(zero))],
        Stroke::new(1.0_f32, Color32::from_gray(70)),
    );
    let v = value.clamp(bottom, top);
    if (v - zero).abs() > 0.01 {
        let body = egui::Rect::from_min_max(
            pos2(rect.left() + 1.0, y(v.min(zero))),
            pos2(rect.right() - 1.0, y(v.max(zero))),
        );
        painter.rect_filled(body, 1.0_f32, color);
    }
    for (t, c) in ticks {
        painter.line_segment(
            [pos2(rect.left() + 1.0, y(*t)), pos2(rect.right() - 1.0, y(*t))],
            Stroke::new(1.5_f32, *c),
        );
    }
}

/// Перевод дБ в долю шкалы между двумя концами.
pub fn db_frac(db: f32, floor: f32, top: f32) -> f32 {
    emath::remap_clamp(db, floor..=top, 0.0..=1.0)
}

/// Число, нарисованное в боксе шириной ровно в `chars` моноширинных знаков, по правому краю.
///
/// Каждый уровень здесь меняется десятки раз в секунду, а обычный `ui.label` широк ровно на свои
/// знаки: «+0.0» — 4, «-12.3» — 5. В горизонтальном ряду это расширяет ряд, а вместе с ним и рамку
/// группы, и соседние рамки едут вбок — индикаторы дёргаются на каждом изменении уровня. Текст сначала
/// размечается, а потом рисуется в боксе, ширина которого зависит только от `chars`.
pub fn readout(ui: &mut Ui, text: &str, chars: usize, color: Color32) {
    let font_id = ui
        .style()
        .text_styles
        .get(&egui::TextStyle::Monospace)
        .cloned()
        .unwrap_or_else(|| egui::FontId::monospace(12.0));
    let unit = ui
        .painter()
        .layout_no_wrap("0".to_owned(), font_id.clone(), color)
        .size()
        .x;
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font_id, color);
    let width = (unit * chars as f32).max(galley.size().x);
    let (rect, _response) = ui.allocate_exact_size(vec2(width, galley.size().y), Sense::hover());
    ui.painter()
        .galley(pos2(rect.right() - galley.size().x, rect.top()), galley, color);
}

// Отсчёты: каждый сведён к постоянному числу знаков (тест ниже это проверяет).

pub fn drive_text(db: f32) -> String {
    format!("{db:+6.1} dB")
}
pub fn tilt_text(db: f32) -> String {
    format!("{db:+6.1} dB")
}
pub fn err_text(db: f32) -> String {
    format!("{db:+7.2} dB")
}
pub fn peak_text(db: f32) -> String {
    format!("{db:+8.2} dBFS")
}
pub fn head_text(db: f32) -> String {
    format!("{db:+7.2} dB")
}
pub fn guard_text(db: f32) -> String {
    format!("{db:+7.2} dB")
}
pub fn latency_text(samples: f32) -> String {
    format!("{samples:4.0} smpl")
}

/// Горизонтальный ползунок, который показывает текст параметра, но водит его по нормализованной
/// шкале — то есть кривая под мышью ровно та, что задал параметр (скос для герц, линейка для дБ).
pub fn norm_slider(ui: &mut Ui, setter: &ParamSetter<'_>, live: &LiveEdits, slot: Slot, param: &FloatParam, width: f32, hint: &str) {
    let value = shown(live, slot, param);
    let start = param.preview_normalized(value);
    let mut t = start;
    let slider = egui::Slider::new(&mut t, 0.0..=1.0)
        .text(param.name())
        .custom_formatter(move |_, _| {
            param.normalized_value_to_string(param.preview_normalized(shown(live, slot, param)), true)
        });
    let response = ui.add_sized(vec2(width, 22.0), slider);
    if response.drag_started() {
        drag_begin(setter, param);
    }
    if response.changed() && t != start {
        if response.dragged() || response.drag_stopped() {
            write_float(setter, live, slot, param, param.preview_plain(t));
        } else {
            set_float(setter, live, slot, param, param.preview_plain(t));
        }
    }
    if response.drag_stopped() {
        drag_end(setter, param);
    }
    response.on_hover_text(hint);
}

/// Небольшая кнопка, которая читается нажатой, когда `on`. Возвращает `Response`, чтобы к ней
/// прицеплялась подсказка, а решение о нажатии принимал вызывающий код.
pub fn toggle(ui: &mut Ui, text: &str, on: bool) -> Response {
    let button = egui::Button::new(text)
        .fill(if on { Color32::from_gray(92) } else { Color32::from_gray(38) })
        .stroke(Stroke::new(
            1.0_f32,
            if on { Color32::from_gray(175) } else { Color32::from_gray(62) },
        ));
    ui.add(button)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nih_plug::prelude::FloatRange;

    /// Отсчёты размечаются в боксах по числу знаков в моноширинном шрифте, поэтому строка другой
    /// длины сдвинула бы интерфейс. Каждое значение, которое ядро может опубликовать, обязано
    /// форматироваться ровно в ту ширину, под которую сведён бокс.
    #[test]
    fn readouts_keep_a_constant_width() {
        let cases: Vec<(fn(f32) -> String, usize, &[f32])> = vec![
            (drive_text, 9, &[0.0, 0.04, 11.5, -11.5, 30.0, -30.0, 120.0, -120.0]),
            (tilt_text, 9, &[0.0, -6.15, -21.54, 12.0, -120.0]),
            (err_text, 10, &[0.0, 0.15, -0.15, 11.5, -11.5, -120.0]),
            (peak_text, 13, &[3.0, 0.0, -0.23, -11.9, -120.0]),
            (head_text, 10, &[0.0, 5.67, -5.67, -120.0]),
            (guard_text, 10, &[0.0, -0.0, -3.22, -120.0]),
        ];
        for (format, width, values) in cases {
            for v in values {
                assert_eq!(
                    format(*v).chars().count(),
                    width,
                    "`{}` at {v} не шириной {width} знаков",
                    format(*v)
                );
            }
        }
        for s in [0.0, 1.0, 64.0, 184.0, 9999.0] {
            assert_eq!(latency_text(s).chars().count(), 9, "латентность {s} отсчётов");
        }
    }

    /// Двусторонняя шкала возбуждения: 0 дБ = возбуждения нет, пределы `Efmin`/`Efmax` симметричны,
    /// за пределы шкалы столбик не вылезает.
    #[test]
    fn bipolar_scale_puts_zero_in_the_middle() {
        let at = |v: f32| db_frac(v, -11.5, 11.5);
        assert_eq!(at(0.0), 0.5);
        assert_eq!(at(11.5), 1.0);
        assert_eq!(at(-11.5), 0.0);
        assert_eq!(at(40.0).clamp(0.0, 1.0), 1.0);
        assert_eq!(at(-40.0).clamp(0.0, 1.0), 0.0);
    }

    /// Виджет обязан показывать то же значение, что видит аудио-тракт. Пока хост молчит, это
    /// припаркованное значение ручки; как только он подтвердил — обычное значение параметра.
    #[test]
    fn a_widget_shows_the_parked_value_while_the_host_is_silent() {
        let param = FloatParam::new("Air target", -6.0, FloatRange::Linear { min: -60.0, max: 12.0 });
        let live = LiveEdits::new();
        let slot = Slot::Target;

        assert_eq!(shown(&live, slot, &param), -6.0);
        live.park(slot.index(), -12.0, param.preview_normalized(-12.0), param.unmodulated_normalized_value());
        assert_eq!(shown(&live, slot, &param), -12.0);

        live.sync(slot.index(), param.unmodulated_normalized_value());
        assert_eq!(shown(&live, slot, &param), -12.0, "молчание хоста не снимает парковку");
    }
}
