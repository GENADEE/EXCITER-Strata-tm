//! Окно редактора. Сверху — то, что крутят каждый день, и четыре живые шкалы; в середине — три группы:
//! контур, пределы возбуждения, страж сибилянтов; снизу — техника.
//!
//! Порядок не косметический: у плагина 20 ручек, и половина из них — буквы из описания Excitation
//! System (`Ka`, `Ta`, `TR`, `Tc`/`TB`, `Te`, `Kf`/`Tf`, `Efmin`/`Efmax`), которые сами по себе ничего
//! не обещают. Поэтому рядом стоят шкалы, которые показывают, что контур делает прямо сейчас:
//! возбуждение `Vfd`, фактический наклон против уставки, пик выхода против потолка и измерение стража
//! против его порога. Тексты подсказок — сокращённый вариант `PARAMS.md`.
//!
//! Геометрия проверена пикселями. Три скриншота (`bench\ui_v1.png`, `ui_v2.png`, `ui_v3.png`) нашли и
//! сняли три дефекта: (1) фон шкалы, близкий к фону панели, делал шкалу невидимой; (2) ряд шкал с
//! числами справа от шкалы не влезал в 1000 px и уезжал за правый край — числа переехали под шкалу;
//! (3) длинные однострочные подписи растягивали рамку группы до ширины панели, и две соседние рамки
//! не помещались вовсе — отсюда `set_max_width` у рамок и короткие строки подписей.
//!
//! Каждое значение ручки читается через `widgets::shown(...)`, то есть через накладку `LiveEdits`:
//! окно и аудио-тракт обязаны видеть одно и то же число, иначе ручка возвращается назад на блоке после
//! щелчка (см. `live.rs`).

use crate::live::{LiveEdits, Slot};
use crate::params::{ExciterParams, WINDOW_MIN_H, WINDOW_MIN_W};
use crate::plugin::Meters;
use crate::widgets;
use excstrata_dsp::OVERSAMPLE_FACTORS;
use nih_plug::prelude::{BoolParam, Editor, ParamSetter};
use nih_plug_egui::egui::{self, Color32, Vec2};
use nih_plug_egui::{create_egui_editor, resizable_window::ResizableWindow};
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// Состояние окна, живущее между кадрами. Пока не используется, но `create_egui_editor` его требует.
#[derive(Default)]
struct GuiState {}

// Подсказки: короткая версия того, что расписано в `PARAMS.md`.

const H_SPLIT: &str = "Частота, выше которой начинается возбуждение. Ниже неё сигнал не трогается. Ниже ручка — гуще и плотнее (задевает середину), выше — только самый верх.";
const H_TARGET: &str = "Уставка наклона верхов: полоса выше «Exciter from» минус середина 1–4 кГц. Это цель контура, а не обещанный наклон: в равновесии наклон чуть ниже уставки. Рабочий диапазон на настоящем материале примерно −12…−3 дБ.";
const H_AMOUNT: &str = "Сколько возбуждённой ветки подмешивать к сухому сигналу. На 0% плагин прозрачен. Измеритель видит верх уже с учётом Amount, поэтому ручка меняет и рабочую точку контура.";
const H_OUT: &str = "Выходная подстройка после сборки: убрать законный прирост уровня (с контуром пик растёт в среднем на +1,5 дБ). Уровень — тут, тембр — в уставке.";
const H_BYPASS: &str = "Возбуждение выключено, задержка остаётся: честное сравнение без щелчка и без смены латентности.";
const H_KA: &str = "Усиление регулятора, дБ на дБ рассогласования. Больше — активнее подтягивает тембр и точнее держит уставку, но на переходах между частями песни заметнее раскачка верха.";
const H_TA: &str = "Инерция регулятора: с какой скоростью он вообще начинает реагировать на рассогласование.";
const H_TR: &str = "Постоянная времени измерителя наклона — «сколько слушать, прежде чем решить». Больше — верх не дёргается в такт слогам; меньше — следит за каждой фразой.";
const H_TE: &str = "Инерция возбудителя: как быстро возбуждение догоняет то, что велел регулятор. Больше — эффект наползает мягко, атаки не подсвечиваются рывком.";
const H_TC: &str = "Компенсатор опережения из образца AVR. Держать 0; крутить, если при большом Ka появился медленный ход верха туда-сюда.";
const H_TB: &str = "Компенсатор запаздывания, пара к Tc. Настраивает форму переходной реакции контура; в обычном пользовании не нужен.";
const H_KF: &str = "Обратная связь по возбуждению: снимает с рассогласования то, сколько уже возбуждали. Предохранитель от самовозбуждения; заодно часть статической ошибки.";
const H_TF: &str = "Постоянная времени обратной связи: на каком временном масштабе работает демпфирование.";
const H_EFMIN: &str = "Нижний предел возбуждения. 0 дБ = возбуждения нет, ниже нуля — верх глушится: на ярком материале контуру должно быть куда уходить.";
const H_EFMAX: &str = "Верхний предел возбуждения: сколько верха плагин имеет право добавить. Больше — тусклый материал дотягивается до уставки, но расход запаса по пику выше.";
const H_CEIL_LINK: &str = "Переменный потолок: если сглаженный пик выхода выше ручки «Ceiling», верхний предел возбуждения опускается. Это не лимитер: защита медленная и держит только сглаженный уровень.";
const H_CEIL_DB: &str = "Уровень, от которого считается запас по пику. Отмечен красной чёрточкой на шкале «пик». Выше него начинается работа потолка: чем ниже ручка, тем раньше возбуждение начинает убавляться.";
const H_CEIL_KP: &str = "На сколько дБ опускается верхний предел возбуждения за каждый дБ перевеса через потолок. По замеру на 12 треках выше 16 смысл кончается: худший пик уже не меняется.";
const H_GUARD_ON: &str = "Если полоса 5–9 кГц громче середины 1–4 кГц больше чем на порог, страж снимает ровно столько же дБ с рассогласования: контур перестаёт разжигать «с-с-с».";
const H_GUARD_DB: &str = "Порог, с которого страж начинается. По замеру на 12 треках сибилянты обычно лежат ниже середины на 8–15 дБ; выше +4 дБ они оказываются на 0,7% блоков.";
const H_OS: &str = "Насколько выше частоты считается насыщение. Без оверсэмплинга гармоники отражаются в слышимую полосу (замер: −21 дБн на 1x против −157 дБн на 4x). Плата — CPU и латентность.";

/// Ширина трёх рамок среднего блока. Сумма с зазорами влезает в окно 1000 px: рамки считаются по
/// содержимому, а содержимое ограничено здесь, иначе одна длинная подпись съедает место двух рамок.
const W_LOOP: f32 = 320.0;
const W_LIMITS: f32 = 290.0;
const W_GUARD: f32 = 250.0;
/// Ручки среднего блока: четыре в ряд — это 4×62 + зазоры, что как раз входит в `W_LOOP`.
const KNOB_MID: f32 = 52.0;

/// Шкала пика: не от пола шума, а от −60 дБFS — иначе столбик реального уровня занимает нижние
/// проценты шкалы и ничего не видно.
const PEAK_FLOOR_DB: f32 = -60.0;
/// Верх шкалы: чуть выше полного уровня, чтобы перевес через 0 дБFS был виден как перевес.
const PEAK_TOP_DB: f32 = 3.0;

pub fn create(params: Arc<ExciterParams>, live: Arc<LiveEdits>, meters: Arc<Meters>) -> Option<Box<dyn Editor>> {
    let egui_state = params.editor_state.clone();
    create_egui_editor(
        egui_state.clone(),
        GuiState::default(),
        |ctx, _state| {
            let mut visuals = egui::Visuals::dark();
            visuals.panel_fill = Color32::from_gray(26);
            visuals.extreme_bg_color = Color32::from_gray(18);
            ctx.set_visuals(visuals);
        },
        move |ctx, setter, _state| {
            ResizableWindow::new("excstrata")
                .min_size(Vec2::new(WINDOW_MIN_W as f32, WINDOW_MIN_H as f32))
                .show(ctx, egui_state.as_ref(), |ui| {
                    egui::TopBottomPanel::top("head").show_inside(ui, |ui| {
                        ui.add_space(4.0);
                        head(ui, &params, &live, setter, &meters);
                        ui.add_space(4.0);
                    });
                    egui::TopBottomPanel::bottom("foot").show_inside(ui, |ui| {
                        ui.add_space(4.0);
                        foot(ui, &params, &live, setter, &meters);
                        ui.add_space(4.0);
                    });
                    egui::CentralPanel::default().show_inside(ui, |ui| {
                        middle(ui, &params, &live, setter, &meters);
                    });
                });
        },
    )
}

/// Верхний блок: обход, четыре главные ручки и четыре живые шкалы.
fn head(ui: &mut egui::Ui, params: &ExciterParams, live: &LiveEdits, setter: &ParamSetter<'_>, meters: &Meters) {
    let text = ui.visuals().text_color();
    let weak = ui.visuals().weak_text_color();

    let vfd = meters.drive_db.load(Ordering::Relaxed);
    let tilt = meters.tilt_db.load(Ordering::Relaxed);
    let target = widgets::shown(live, Slot::Target, &params.target);
    let headroom = meters.headroom_db.load(Ordering::Relaxed);
    let peak = meters.out_peak_db.load(Ordering::Relaxed);
    let sib = meters.sib_mid_db.load(Ordering::Relaxed);
    let guard = meters.guard_db.load(Ordering::Relaxed);
    let ef_min = widgets::shown(live, Slot::EfMin, &params.ef_min);
    let ef_max = widgets::shown(live, Slot::EfMax, &params.ef_max);
    let ceiling_db = widgets::shown(live, Slot::Ceiling, &params.ceiling);
    let ceiling_gain = widgets::shown(live, Slot::CeilingGain, &params.ceiling_gain);
    let ceiling = effective_ceiling(
        widgets::shown_flag(live, Slot::HeadroomLink, &params.headroom_link),
        ef_min,
        ef_max,
        headroom,
        ceiling_gain,
    );

    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            let bypassed = widgets::shown_flag(live, Slot::Bypass, &params.bypass);
            toggle_hint(
                ui,
                setter,
                live,
                Slot::Bypass,
                &params.bypass,
                if bypassed { "BYPASSED" } else { "ACTIVE" },
                bypassed,
                H_BYPASS,
            );
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.add(widgets::Knob::new(setter, Slot::Split, live, &params.split).with_hint(H_SPLIT));
                ui.add(widgets::Knob::new(setter, Slot::Target, live, &params.target).with_hint(H_TARGET));
                ui.add(widgets::Knob::new(setter, Slot::Amount, live, &params.amount).with_hint(H_AMOUNT));
                ui.add(widgets::Knob::new(setter, Slot::OutGain, live, &params.out_gain).with_hint(H_OUT));
            });
        });

        ui.separator();

        ui.horizontal(|ui| {
            // 1. Возбуждение. Двусторонняя шкала: ниже нуля — верх глушится. Красная отметка — тот
            //    верхний предел, который ядро держит сейчас: без неё «регулятор сидит на пределе»
            //    выглядит как сломанная шкала.
            meter_column(
                ui,
                "Vfd",
                weak,
                |ui| {
                    widgets::meter_bipolar(
                        ui,
                        26.0,
                        100.0,
                        vfd,
                        0.0,
                        ef_max + 1.0,
                        ef_min - 1.0,
                        &[(ceiling, Color32::from_rgb(240, 90, 90))],
                        Color32::from_rgb(90, 170, 230),
                    );
                },
                &[
                    (widgets::drive_text(vfd), text),
                    (format!("потолок {ceiling:+6.1}"), weak),
                ],
            );

            // 2. Наклон против уставки: отметка — то, к чему контур стремится.
            meter_column(
                ui,
                "наклон",
                weak,
                |ui| {
                    widgets::meter_bipolar(
                        ui,
                        26.0,
                        100.0,
                        tilt,
                        0.0,
                        12.0,
                        -30.0,
                        &[(target, Color32::from_rgb(240, 90, 90))],
                        Color32::from_rgb(120, 200, 140),
                    );
                },
                &[
                    (widgets::tilt_text(tilt), text),
                    (format!("уставка {target:+6.1}"), weak),
                    (format!("ошибка {:>+6.2}", target - tilt), weak),
                ],
            );

            // 3. Пик выхода и потолок: отметка — уровень ручки `Ceiling`, от которого считается запас.
            meter_column(
                ui,
                "пик",
                weak,
                |ui| {
                    widgets::meter(
                        ui,
                        26.0,
                        100.0,
                        widgets::db_frac(peak, PEAK_FLOOR_DB, PEAK_TOP_DB),
                        Some(widgets::db_frac(ceiling_db, PEAK_FLOOR_DB, PEAK_TOP_DB)),
                        Color32::from_rgb(80, 200, 120),
                    );
                },
                &[
                    (widgets::peak_text(peak), text),
                    (format!("запас {}", head_brief(headroom)), weak),
                    (format!("потолок {ceiling_db:+6.2}"), weak),
                ],
            );

            // 4. Страж: сырое измерение до всякой отсечки, иначе непонятно, молчит он или ему нечего
            //    ловить.
            meter_column(
                ui,
                "сибилянты",
                weak,
                |ui| {
                    widgets::meter_bipolar(
                        ui,
                        26.0,
                        100.0,
                        sib,
                        0.0,
                        15.0,
                        -30.0,
                        &[(widgets::shown(live, Slot::GuardDb, &params.guard_db), Color32::from_rgb(240, 90, 90))],
                        if guard < 0.0 { Color32::from_rgb(230, 150, 80) } else { Color32::from_rgb(120, 200, 140) },
                    );
                },
                &[
                    (widgets::tilt_text(sib), text),
                    (format!("порог {:>+6.1}", widgets::shown(live, Slot::GuardDb, &params.guard_db)), weak),
                    (format!("снял {:>+6.2}", guard), weak),
                ],
            );
        });
    });
}

/// Тот же потолок, что считает ядро: `Efmax` плюс `Kp` дБ на каждый дБ сверх потолка по пиковому
/// запасу, но не ниже `Efmin`. Формула повторяется здесь и в `excstrata-dsp::exciter::process`: если
/// ядро её поменяет, отметка на шкале начнёт врать.
fn effective_ceiling(linked: bool, ef_min: f32, ef_max: f32, headroom_db: f32, kp: f32) -> f32 {
    if linked {
        (ef_max + kp * headroom_db.min(0.0)).max(ef_min)
    } else {
        ef_max
    }
}

/// Запас по пику в те же 6 знаков, что и остальные числа: на тишине ядро отдаёт +239 дБ, и это число
/// расширило бы ряд шкал.
fn head_brief(db: f32) -> String {
    format!("{db:>+6.1}")
}

/// Колонка шкалы: подпись сверху, сама шкала, под ней числа. Числа под шкалой, а не справа: справа ряд
/// из четырёх шкал не влезает в окно и уезжает за правый край (замер по `bench\ui_v1.png`).
fn meter_column(
    ui: &mut egui::Ui,
    caption: &str,
    weak: Color32,
    meter: impl FnOnce(&mut egui::Ui),
    readouts: &[(String, Color32)],
) {
    ui.vertical(|ui| {
        ui.label(egui::RichText::new(caption).small().color(weak));
        meter(ui);
        for (line, color) in readouts {
            // Ширина колонки постоянная: формат чисел фиксированный, и строка не должна дёргаться от
            // того, что у числа появился минус.
            widgets::readout(ui, line, line.chars().count().max(9), *color);
        }
    });
}

/// Средний блок: три группы ручек. Выравнивание по верху, а не по центру: `ui.horizontal` центрирует
/// предмет по высоте ряда «на данный момент», из-за чего вторая рамка оказывается ниже первой, третья
/// — ниже второй, и egui отвечает полосой прокрутки.
fn middle(ui: &mut egui::Ui, params: &ExciterParams, live: &LiveEdits, setter: &ParamSetter<'_>, meters: &Meters) {
    let weak = ui.visuals().weak_text_color();
    let vfd = meters.drive_db.load(Ordering::Relaxed);
    let headroom = meters.headroom_db.load(Ordering::Relaxed);
    let sib = meters.sib_mid_db.load(Ordering::Relaxed);
    let guard = meters.guard_db.load(Ordering::Relaxed);
    let ka = widgets::shown(live, Slot::Ka, &params.ka);
    let kf = widgets::shown(live, Slot::Kf, &params.kf);

    ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_max_width(W_LOOP);
            // Внутри рамки макет наследуется от родителя, а родитель у нас идёт слева направо: без
            // явной вертикальной раскладки подпись и оба ряда ручек выстраиваются в одну линию, рамка
            // раздувается до 600 px, и две соседние рамки уезжают за край окна (замер по
            // `bench\ui_v4.png`).
            ui.vertical(|ui| {
            ui.label(egui::RichText::new("Контур регулирования").strong());
            ui.horizontal(|ui| {
                ui.add(widgets::Knob::new(setter, Slot::Ka, live, &params.ka).with_size(KNOB_MID).with_hint(H_KA));
                ui.add(widgets::Knob::new(setter, Slot::Ta, live, &params.ta).with_size(KNOB_MID).with_hint(H_TA));
                ui.add(widgets::Knob::new(setter, Slot::Tr, live, &params.tr).with_size(KNOB_MID).with_hint(H_TR));
                ui.add(widgets::Knob::new(setter, Slot::Te, live, &params.te).with_size(KNOB_MID).with_hint(H_TE));
            });
            ui.horizontal(|ui| {
                ui.add(widgets::Knob::new(setter, Slot::Tc, live, &params.tc).with_size(KNOB_MID).with_hint(H_TC));
                ui.add(widgets::Knob::new(setter, Slot::Tb, live, &params.tb).with_size(KNOB_MID).with_hint(H_TB));
                ui.add(widgets::Knob::new(setter, Slot::Kf, live, &params.kf).with_size(KNOB_MID).with_hint(H_KF));
                ui.add(widgets::Knob::new(setter, Slot::Tf, live, &params.tf).with_size(KNOB_MID).with_hint(H_TF));
            });
            // Равновесие контура: погрешность предсказуема, и её видно на шкале «наклон» сверху.
            ui.label(egui::RichText::new("ошибка = Vfd·(1/Ka + Kf)").small().color(weak));
            ui.label(
                egui::RichText::new(format!(
                    "при Vfd {vfd:+.1} дБ ошибка ≈ {:+.2} дБ",
                    vfd * (1.0 / ka.max(0.01) + kf)
                ))
                .small()
                .color(weak),
            );
            });
        });

        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_max_width(W_LIMITS);
            ui.vertical(|ui| {
            ui.label(egui::RichText::new("Пределы возбуждения").strong());
            ui.horizontal(|ui| {
                ui.add(widgets::Knob::new(setter, Slot::EfMin, live, &params.ef_min).with_size(KNOB_MID).with_hint(H_EFMIN));
                ui.add(widgets::Knob::new(setter, Slot::EfMax, live, &params.ef_max).with_size(KNOB_MID).with_hint(H_EFMAX));
            });
            let linked = widgets::shown_flag(live, Slot::HeadroomLink, &params.headroom_link);
            // Кнопка и строка про предел — в одном ряду. По отдельности они набегали друг на друга:
            // на скриншотах `ui_v5` и `ui_v6` подпись «верхний предел сейчас» ложилась ровно под кнопку
            // «ПОТОЛОК ЗА ПИКОМ» и пряталась под ней.
            ui.horizontal(|ui| {
                toggle_hint(ui, setter, live, Slot::HeadroomLink, &params.headroom_link, "ПОТОЛОК ЗА ПИКОМ", linked, H_CEIL_LINK);
                let ceiling = effective_ceiling(
                    linked,
                    widgets::shown(live, Slot::EfMin, &params.ef_min),
                    widgets::shown(live, Slot::EfMax, &params.ef_max),
                    headroom,
                    widgets::shown(live, Slot::CeilingGain, &params.ceiling_gain),
                );
                ui.label(
                    egui::RichText::new(format!("предел сейчас {ceiling:+.1} дБ"))
                        .small()
                        .color(weak),
                );
            });
            ui.add_space(4.0);
            // Ручки потолка рядом с пределом возбуждения, а не внизу: без шкалы пика ручка «Ceiling»
            // была неотличима от ручки громкости, теперь на шкале есть красная отметка этого уровня.
            ui.horizontal(|ui| {
                ui.add(widgets::Knob::new(setter, Slot::Ceiling, live, &params.ceiling).with_size(KNOB_MID).with_hint(H_CEIL_DB));
                ui.add(widgets::Knob::new(setter, Slot::CeilingGain, live, &params.ceiling_gain).with_size(KNOB_MID).with_hint(H_CEIL_KP));
            });
            ui.label(egui::RichText::new("ниже нуля — контур глушит верх").small().color(weak));
            });
        });

        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_max_width(W_GUARD);
            ui.vertical(|ui| {
            ui.label(egui::RichText::new("Страж сибилянтов").strong());
            let on = widgets::shown_flag(live, Slot::GuardOn, &params.guard_on);
            toggle_hint(ui, setter, live, Slot::GuardOn, &params.guard_on, if on { "СТРАЖ ВКЛ" } else { "СТРАЖ ВЫКЛ" }, on, H_GUARD_ON);
            ui.add(widgets::Knob::new(setter, Slot::GuardDb, live, &params.guard_db).with_size(KNOB_MID).with_hint(H_GUARD_DB));
            ui.label(egui::RichText::new(format!("измерение {sib:+.1} дБ")).small().color(weak));
            ui.label(
                egui::RichText::new(format!(
                    "порог {:+.1} дБ, снято {guard:+.2}",
                    widgets::shown(live, Slot::GuardDb, &params.guard_db)
                ))
                .small()
                .color(weak),
            );
            });
        });
    });
}

/// Нижний блок: оверсэмплинг и латентность — то, что меняет цену и задержку, и что надо видеть.
fn foot(ui: &mut egui::Ui, params: &ExciterParams, live: &LiveEdits, setter: &ParamSetter<'_>, meters: &Meters) {
    let weak = ui.visuals().weak_text_color();
    let text = ui.visuals().text_color();
    let current = widgets::shown_int(live, Slot::Oversample, &params.oversample);

    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("Oversample").strong());
        for (index, factor) in OVERSAMPLE_FACTORS.iter().enumerate() {
            let response = widgets::toggle(ui, &format!("{factor}x"), current == index as i32);
            if response.clicked() {
                widgets::set_int(setter, live, Slot::Oversample, &params.oversample, index as i32);
            }
        }
        ui.separator();
        let latency = meters.latency.load(Ordering::Relaxed);
        widgets::readout(ui, &widgets::latency_text(latency), 9, text);
        ui.label(
            egui::RichText::new("задержка общая: разделитель + антиалиас каскада; меняется вместе с фактором")
                .small()
                .color(weak),
        )
        .on_hover_text(H_OS);
    });
}

/// Кнопка-переключатель с подсказкой: щелчок пишет в параметр полный жест (начало, значение, конец).
fn toggle_hint(
    ui: &mut egui::Ui,
    setter: &ParamSetter<'_>,
    live: &LiveEdits,
    slot: Slot,
    param: &BoolParam,
    text: &str,
    on: bool,
    hint: &str,
) {
    let response = widgets::toggle(ui, text, on).on_hover_text(hint);
    if response.clicked() {
        widgets::set_bool(setter, live, slot, param, !on);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Отметка «текущий верхний предел» на шкале `Vfd` обязана считаться так же, как в ядре:
    /// `Efmax + Kp·запас`, но не ниже `Efmin`, и только когда ссылка включена.
    #[test]
    fn ceiling_mark_matches_the_core_rule() {
        let (lo, hi) = (-11.5f32, 11.5f32);
        // Запас положительный (пик ниже потолка) — предел равен ручке `Drive max`.
        assert_eq!(effective_ceiling(true, lo, hi, 5.0, 4.0), hi);
        // Пик на 1 дБ выше потолка — предел опущен на `Kp` дБ (заводское `Kp` = 4).
        assert_eq!(effective_ceiling(true, lo, hi, -1.0, 4.0), hi - 4.0);
        // Ручка `Kp` меняет не только отметку, но и то, как быстро предел уходит вниз.
        assert_eq!(effective_ceiling(true, lo, hi, -1.0, 16.0), hi - 16.0);
        // Очень большой перевес — предел не уходит ниже `Drive min`.
        assert_eq!(effective_ceiling(true, lo, hi, -50.0, 4.0), lo);
        // Ссылка выключена — предел всегда равен ручке.
        assert_eq!(effective_ceiling(false, lo, hi, -50.0, 16.0), hi);
    }

    /// Числа в колонках шкал не должны разъезжаться по ширине: `head_brief` держит те же 6 знаков,
    /// что и остальные отсчёты, даже когда ядро на тишине отдаёт +239 дБ.
    #[test]
    fn headroom_brief_keeps_the_column_width() {
        for v in [0.0f32, 5.6, -5.6, 239.8, -239.8] {
            assert_eq!(head_brief(v).chars().count(), 6, "`{}` при {v}", head_brief(v));
        }
        // Строка «потолок −12.00» в колонке пика тоже постоянная по ширине: 14 знаков при любом
        // положении ручки потолка в её диапазоне −12…+3.
        for v in [-12.0f32, -0.17, 0.0, 3.0] {
            assert_eq!(format!("потолок {v:+6.2}").chars().count(), 14, "потолок {v}");
        }
    }

    /// Рамки среднего блока должны влезать в окно по ширине вместе с зазорами: три рамки, два зазора
    /// по 8 px и поля панели по 8 px с каждой стороны.
    #[test]
    fn middle_frames_fit_the_window() {
        let needed = W_LOOP + W_LIMITS + W_GUARD + 2.0 * 8.0 + 2.0 * 8.0;
        assert!(
            needed <= WINDOW_MIN_W as f32,
            "рамки просят {needed} px, а окно по минимуму {WINDOW_MIN_W} px"
        );
        // Четыре ручки в ряд: размер ручки + поля виджета (10 px) и три зазора.
        let row = 4.0 * (KNOB_MID + 10.0) + 3.0 * 8.0;
        assert!(row <= W_LOOP - 16.0, "ряд ручек просит {row} px, рамка даёт {}", W_LOOP - 16.0);
        // В рамке «Пределы» рядом с `Efmin`/`Efmax` приехали ещё две ручки потолка: тот же расчёт
        // обязан проходить и для неё, иначе ряд вылезет за рамку и окно получит горизонтальный сдвиг.
        assert!(row <= W_LIMITS - 16.0, "ряд из четырёх ручек просит {row} px, рамка «Пределы» даёт {}", W_LIMITS - 16.0);
    }
}
