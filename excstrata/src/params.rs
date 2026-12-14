//! Все ручки плагина и единственное место, где из них собирается `ExciterConfig`.
//!
//! Ядро принимает обычные числа (Гц, дБ, мс) и само всё сглаживает, поэтому параметры хранятся в тех же
//! единицах, что и конфиг: мост — простая копия, а в списке параметров хоста видны те же числа, что
//! считает алгоритм (буквы `TR`, `Ta`, `TB/Tc`, `Te`, `Kf/Tf`, `Efmin/Efmax` — из описания Excitation
//! System, см. `ALGORITHM.md`).
//!
//! Вторая половина моста — [`LiveEdits`]: пока хост не подтвердил нашу правку, конфиг собирается из
//! припаркованного редактором значения. Поэтому `to_config` принимает накладку, а `sync_live` раз на
//! блок сверяет её с тем, что сообщает хост.

use crate::live::{LiveEdits, Slot};
use excstrata_dsp::exciter::ExciterConfig;
use excstrata_dsp::OVERSAMPLE_FACTORS;
use nih_plug::prelude::*;
use nih_plug_egui::EguiState;
use std::sync::Arc;

/// Размер окна редактора по первому открытию. Дальше его помнит хост (`editor_state`), а эти числа —
/// только старт и минимум: меньше редактор не должен становиться, иначе ручки и шкалы начнут наезжать.
/// Минимум по высоте поднят с 460 до 500, когда в рамку «Пределы» приехали ручки потолка: ниже 500 px
/// третья рамка среднего блока уже не помещается и egui отвечает полосой прокрутки.
pub const WINDOW_W: u32 = 1000;
pub const WINDOW_H: u32 = 520;
pub const WINDOW_MIN_W: u32 = 900;
pub const WINDOW_MIN_H: u32 = 500;

/// Ручка в дБ: линейно в дБ, потому и уху, и алгоритму так привычнее.
fn db(name: &str, default: f32, min: f32, max: f32) -> FloatParam {
    FloatParam::new(name, default, FloatRange::Linear { min, max })
        .with_unit(" dB")
        .with_value_to_string(formatters::v2s_f32_rounded(2))
}

/// Время в миллисекундах со скосом: быстрый край такой же достижимый, как медленный.
fn ms(name: &str, default: f32, min: f32, max: f32) -> FloatParam {
    FloatParam::new(
        name,
        default,
        FloatRange::Skewed { min, max, factor: FloatRange::skew_factor(0.90) },
    )
    .with_unit(" ms")
    .with_value_to_string(formatters::v2s_f32_rounded(3))
}

/// Частота по экспоненте: одинаковый ход ручки — одинаковый множитель герц, то есть октава занимает
/// одно и то же расстояние где угодно (12.12.2026: ручка `Exciter from` переехала со скоса на
/// настоящую экспоненциальную шкалу). `Skewed` так не умеет: у него середина ручки — это арифметическая
/// середина диапазона, а не геометрическая, и на диапазоне 13 октав низ ручки был почти бесполезен.
/// Требует `0 < min < max` — для частот это всегда так.
fn hz(name: &str, default: f32, min: f32, max: f32) -> FloatParam {
    FloatParam::new(name, default, FloatRange::Exponential { min, max })
        .with_unit(" Hz")
        .with_value_to_string(formatters::v2s_f32_hz_then_khz(1))
}

/// Безразмерная ручка (усиление контура, коэффициент обратной связи).
fn unitless(name: &str, default: f32, min: f32, max: f32) -> FloatParam {
    FloatParam::new(
        name,
        default,
        FloatRange::Skewed { min, max, factor: FloatRange::skew_factor(0.90) },
    )
    .with_value_to_string(formatters::v2s_f32_rounded(3))
}

/// Индекс ручки oversample -> фактор из таблицы. Вне списка — то же значение, которое приняло бы ядро.
fn oversample_factor(index: i32, fallback: usize) -> usize {
    OVERSAMPLE_FACTORS.get(index.clamp(0, 5) as usize).copied().unwrap_or(fallback)
}

#[derive(Params)]
pub struct ExciterParams {
    /// Размер и положение окна редактора. Это не параметр: `#[persist]` говорит их просто сохранять.
    #[persist = "editor-state"]
    pub editor_state: Arc<EguiState>,

    #[id = "bypass"]
    pub bypass: BoolParam,

    // ---- что возбуждаем ----
    #[id = "split"]
    pub split: FloatParam,
    #[id = "target"]
    pub target: FloatParam,
    #[id = "amount"]
    pub amount: FloatParam,
    #[id = "outgain"]
    pub out_gain: FloatParam,

    // ---- контур (буквы из описания Excitation System) ----
    #[id = "kareg"]
    pub ka: FloatParam,
    #[id = "tareg"]
    pub ta: FloatParam,
    #[id = "trmeas"]
    pub tr: FloatParam,
    #[id = "tclead"]
    pub tc: FloatParam,
    #[id = "tblag"]
    pub tb: FloatParam,
    #[id = "tefield"]
    pub te: FloatParam,
    #[id = "kfdamp"]
    pub kf: FloatParam,
    #[id = "tfdamp"]
    pub tf: FloatParam,
    #[id = "efmin"]
    pub ef_min: FloatParam,
    #[id = "efmax"]
    pub ef_max: FloatParam,
    #[id = "hrlink"]
    pub headroom_link: BoolParam,

    // ---- vstab: страж сибилянтов ----
    #[id = "guardon"]
    pub guard_on: BoolParam,
    #[id = "guarddb"]
    pub guard_db: FloatParam,

    // ---- техника ----
    /// Индекс в `excstrata_dsp::OVERSAMPLE_FACTORS`: 0 = 1x, 2 = 4x, 5 = 32x.
    #[id = "oversample"]
    pub oversample: IntParam,

    // ---- потолок защиты по пику ----
    /// Добавлены в конец списка, а не в группу «Пределы»: номер параметра, который видит хост, — это
    /// позиция здесь, и вставка в середину сдвинула бы уже сохранённые состояния проектов. В окне они
    /// стоят в своей группе («Пределы возбуждения»), порядок ручек в окне от порядка в списке не зависит.
    #[id = "ceiling"]
    pub ceiling: FloatParam,
    #[id = "ceilgain"]
    pub ceiling_gain: FloatParam,
}

impl Default for ExciterParams {
    fn default() -> Self {
        // Значения по умолчанию берём у самого алгоритма, чтобы ручка стартовала там же, где он.
        let d = ExciterConfig::default();
        let os_index = OVERSAMPLE_FACTORS
            .iter()
            .position(|v| *v == d.oversample)
            .unwrap_or(0) as i32;
        Self {
            editor_state: EguiState::from_size(WINDOW_W, WINDOW_H),
            bypass: BoolParam::new("Bypass", false),
            // 1 кГц — низ шкалы: ниже разделитель на 129 отсчётах уже не даёт честного подавления
            // (см. `ALGORITHM.md`), а середина 1–4 кГц и так уезжает в возбуждаемую полосу.
            split: hz("Exciter from", d.split_hz as f32, 1000.0, 20_000.0),
            target: db("Air target", d.target_db as f32, -60.0, 12.0),
            amount: FloatParam::new("Amount", (d.amount * 100.0) as f32, FloatRange::Linear { min: 0.0, max: 100.0 })
                .with_unit("%")
                .with_value_to_string(formatters::v2s_f32_rounded(1)),
            out_gain: db("Output", d.out_db as f32, -12.0, 12.0),
            ka: unitless("Loop gain Ka", d.loop_gain as f32, 0.2, 20.0),
            ta: ms("Regulator Ta", d.reg_ms as f32, 0.0, 50.0),
            tr: ms("Measure TR", d.meas_ms as f32, 1.0, 200.0),
            tc: ms("Lead Tc", d.lead_ms as f32, 0.0, 100.0),
            tb: ms("Lag TB", d.lag_ms as f32, 0.0, 100.0),
            te: ms("Field Te", d.field_ms as f32, 0.0, 200.0),
            kf: unitless("Damping Kf", d.damp_gain as f32, 0.001, 1.0),
            tf: ms("Damping Tf", d.damp_ms as f32, 1.0, 500.0),
            ef_min: db("Drive min", d.ef_min_db as f32, -30.0, 0.0),
            ef_max: db("Drive max", d.ef_max_db as f32, 0.0, 30.0),
            headroom_link: BoolParam::new("Ceiling follows peak", d.headroom_link),
            guard_on: BoolParam::new("Sibilance guard", d.guard_on),
            guard_db: db("Guard threshold", d.guard_db as f32, -6.0, 30.0),
            oversample: IntParam::new("Oversample", os_index, IntRange::Linear { min: 0, max: 5 }),
            // Потолок защиты по пику и его крутизна. Ручками они стали только вместе со шкалой пика на
            // экране: без индикатора пика ручка «Ceiling» неотличима от ручки громкости. Числа сняты с
            // 12 треков (см. `ALGORITHM.md`), и теперь их можно перемерять на слух, не пересобирая плагин.
            ceiling: db("Ceiling", d.ceiling_db as f32, -12.0, 3.0),
            ceiling_gain: unitless("Ceiling gain Kp", d.ceiling_gain as f32, 1.0, 16.0),
        }
    }
}

impl ExciterParams {
    /// Значение ручки с учётом накладки: если редактор только что крутанул эту ручку и хост ещё не
    /// ответил, берём припаркованное значение, а не то, что сейчас лежит в параметре.
    fn knob(&self, live: &LiveEdits, slot: Slot, p: &FloatParam) -> f64 {
        match live.plain(slot.index()) {
            Some(v) => v as f64,
            None => p.value() as f64,
        }
    }

    fn count(&self, live: &LiveEdits, slot: Slot, p: &IntParam) -> i32 {
        live.plain(slot.index())
            .map(|v| v.round() as i32)
            .unwrap_or_else(|| p.value())
    }

    fn flag(&self, live: &LiveEdits, slot: Slot, p: &BoolParam) -> bool {
        live.plain(slot.index())
            .map(|v| v != 0.0)
            .unwrap_or_else(|| p.value())
    }

    /// Ручки -> конфиг. Единственная такая функция: что показывает хост, то алгоритм и получает.
    pub fn to_config(&self, live: &LiveEdits) -> ExciterConfig {
        let d = ExciterConfig::default();
        ExciterConfig {
            split_hz: self.knob(live, Slot::Split, &self.split),
            target_db: self.knob(live, Slot::Target, &self.target),
            amount: self.knob(live, Slot::Amount, &self.amount) * 0.01,
            loop_gain: self.knob(live, Slot::Ka, &self.ka),
            meas_ms: self.knob(live, Slot::Tr, &self.tr),
            reg_ms: self.knob(live, Slot::Ta, &self.ta),
            lead_ms: self.knob(live, Slot::Tc, &self.tc),
            lag_ms: self.knob(live, Slot::Tb, &self.tb),
            field_ms: self.knob(live, Slot::Te, &self.te),
            damp_gain: self.knob(live, Slot::Kf, &self.kf),
            damp_ms: self.knob(live, Slot::Tf, &self.tf),
            ef_min_db: self.knob(live, Slot::EfMin, &self.ef_min),
            ef_max_db: self.knob(live, Slot::EfMax, &self.ef_max),
            headroom_link: self.flag(live, Slot::HeadroomLink, &self.headroom_link),
            ceiling_db: self.knob(live, Slot::Ceiling, &self.ceiling),
            ceiling_gain: self.knob(live, Slot::CeilingGain, &self.ceiling_gain),
            guard_on: self.flag(live, Slot::GuardOn, &self.guard_on),
            guard_db: self.knob(live, Slot::GuardDb, &self.guard_db),
            oversample: oversample_factor(self.count(live, Slot::Oversample, &self.oversample), d.oversample),
            // Разделитель полосы — проектное решение, не ручка (см. `ExciterConfig::split`).
            split: d.split,
            out_db: self.knob(live, Slot::OutGain, &self.out_gain),
            bypass: self.flag(live, Slot::Bypass, &self.bypass),
        }
    }

    /// Раз на блок из аудио-тракта: сказать накладке, что хост сейчас думает о каждой ручке. Только
    /// так парковка понимает, что её работа кончилась (или что параметр тронул сам хост).
    ///
    /// `unmodulated_normalized_value` — значение без модуляции: нас интересует, что прислал хост, а не
    /// что получилось после LFO, которого у нас всё равно нет.
    pub fn sync_live(&self, live: &LiveEdits) {
        live.sync(Slot::Bypass.index(), self.bypass.unmodulated_normalized_value());
        live.sync(Slot::Split.index(), self.split.unmodulated_normalized_value());
        live.sync(Slot::Target.index(), self.target.unmodulated_normalized_value());
        live.sync(Slot::Amount.index(), self.amount.unmodulated_normalized_value());
        live.sync(Slot::OutGain.index(), self.out_gain.unmodulated_normalized_value());
        live.sync(Slot::Ka.index(), self.ka.unmodulated_normalized_value());
        live.sync(Slot::Ta.index(), self.ta.unmodulated_normalized_value());
        live.sync(Slot::Tr.index(), self.tr.unmodulated_normalized_value());
        live.sync(Slot::Tc.index(), self.tc.unmodulated_normalized_value());
        live.sync(Slot::Tb.index(), self.tb.unmodulated_normalized_value());
        live.sync(Slot::Te.index(), self.te.unmodulated_normalized_value());
        live.sync(Slot::Kf.index(), self.kf.unmodulated_normalized_value());
        live.sync(Slot::Tf.index(), self.tf.unmodulated_normalized_value());
        live.sync(Slot::EfMin.index(), self.ef_min.unmodulated_normalized_value());
        live.sync(Slot::EfMax.index(), self.ef_max.unmodulated_normalized_value());
        live.sync(Slot::Ceiling.index(), self.ceiling.unmodulated_normalized_value());
        live.sync(Slot::CeilingGain.index(), self.ceiling_gain.unmodulated_normalized_value());
        live.sync(Slot::HeadroomLink.index(), self.headroom_link.unmodulated_normalized_value());
        live.sync(Slot::GuardOn.index(), self.guard_on.unmodulated_normalized_value());
        live.sync(Slot::GuardDb.index(), self.guard_db.unmodulated_normalized_value());
        live.sync(Slot::Oversample.index(), self.oversample.unmodulated_normalized_value());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_dsp_defaults() {
        let p = ExciterParams::default();
        let live = LiveEdits::new();
        let c = p.to_config(&live);
        let d = ExciterConfig::default();
        assert_eq!(c.split_hz, d.split_hz);
        assert_eq!(c.target_db, d.target_db);
        assert!((c.amount - d.amount).abs() < 1e-6);
        assert_eq!(c.oversample, d.oversample);
        assert_eq!(c.ef_max_db, d.ef_max_db);
        // Потолок — единственное заводское число с двумя знаками после запятой (−0,17): параметр носит
        // f32, поэтому обратно в f64 оно приходит как −0,170000001788. Сравнение по модулю, а не точное.
        assert!(
            (c.ceiling_db - d.ceiling_db).abs() < 1e-6,
            "ручка потолка вернула {:#?}",
            c.ceiling_db
        );
        assert_eq!(c.ceiling_gain, d.ceiling_gain);
    }

    #[test]
    fn oversample_index_maps_to_the_table() {
        let fallback = ExciterConfig::default().oversample;
        for (idx, want) in OVERSAMPLE_FACTORS.iter().enumerate() {
            assert_eq!(oversample_factor(idx as i32, fallback), *want, "индекс {idx}");
        }
        // За пределом списка — значение по умолчанию, которое ядро и так бы приняло.
        assert!(OVERSAMPLE_FACTORS.contains(&oversample_factor(99, fallback)));
        assert!(OVERSAMPLE_FACTORS.contains(&oversample_factor(-4, fallback)));
    }

    /// Смысл накладки одной строкой: пока хост молчит, конфиг собирается из того, что велел редактор,
    /// а не из того, что до сих пор лежит в параметре. Без этого ручка в окне уехала бы, а звук — нет.
    #[test]
    fn a_parked_knob_wins_until_the_host_answers() {
        let p = ExciterParams::default();
        let live = LiveEdits::new();
        let slot = Slot::Target.index();
        let before = p.target.unmodulated_normalized_value();

        live.park(slot, -12.0, p.target.preview_normalized(-12.0), before);
        assert_eq!(p.to_config(&live).target_db, -12.0);

        // Хост молчит (держит значение до правки) — парковка всё ещё держится и после блока.
        p.sync_live(&live);
        assert_eq!(p.to_config(&live).target_db, -12.0);

        // Хост подтвердил — параметр сам несёт наше значение, и дальше конфиг собирается с него.
        live.sync(slot, p.target.preview_normalized(-12.0));
        assert_eq!(live.plain(slot), None);
    }

    /// Ручки потолка перестали быть проектными числами: их смысл в том, что их можно померять на слух,
    /// не пересобирая плагин. Проверка, что диапазон ручки накрывает то, что ядро умеет принимать.
    #[test]
    fn ceiling_knobs_cover_the_range_the_core_sees() {
        let p = ExciterParams::default();
        let live = LiveEdits::new();
        let d = ExciterConfig::default();
        let slot = Slot::Ceiling.index();
        let before = p.ceiling.unmodulated_normalized_value();

        // Заводской потолок — на шкале пика между −60 и +3 дБFS, то есть отметка всегда видна.
        let c = p.to_config(&live);
        assert!(c.ceiling_db > -60.0 && c.ceiling_db < 3.0);

        // Ручка вниз до −12 дБFS достижима и доходит до конфига.
        live.park(slot, -12.0, p.ceiling.preview_normalized(-12.0), before);
        assert_eq!(p.to_config(&live).ceiling_db, -12.0);

        // Крутизна потолка `Kp`: 1 дБ за дБ — минимум ручки, 16 — максимум; замер 27.11 показывал, что
        // выше 16 худший пик уже не меняется, то есть дальше крутить бессмысленно.
        let gs = Slot::CeilingGain.index();
        let gbefore = p.ceiling_gain.unmodulated_normalized_value();
        live.park(gs, 1.0, p.ceiling_gain.preview_normalized(1.0), gbefore);
        assert_eq!(p.to_config(&live).ceiling_gain, 1.0);
        live.park(gs, 16.0, p.ceiling_gain.preview_normalized(16.0), gbefore);
        assert_eq!(p.to_config(&live).ceiling_gain, 16.0);
        assert!(d.ceiling_gain > 1.0 && d.ceiling_gain < 16.0);
    }

    /// Ручка `Exciter from` — экспоненциальная, от 1 кГц до 20 кГц.
    ///
    /// Середина ручки — геометрическая середина диапазона (√(1000·20000) = 4472 Гц), а не
    /// арифметическая (10 500 Гц): на линейной шкале весь полезный ход разделителя умещался в
    /// последние четверть оборота, и ручка в верхней половине почти ничего не меняла.
    #[test]
    fn the_split_knob_is_logarithmic_from_1k_to_20k() {
        let p = ExciterParams::default();

        assert_eq!(p.split.preview_plain(0.0), 1000.0);
        assert_eq!(p.split.preview_plain(1.0), 20_000.0);
        let mid = p.split.preview_plain(0.5);
        assert!(
            (mid - (20_000_000.0f32).sqrt()).abs() < 1.0,
            "середина ручки: {mid} Гц, ожидали 4472"
        );

        // Удвоение частоты — на одной и той же позиции шкалы, где бы ни начался отсчёт: ровно столько
        // же градусов ручки стоит 1→2 кГц, и 2→4 кГц, и 5→10 кГц.
        let octave = p.split.preview_normalized(2000.0);
        assert!((p.split.preview_normalized(4000.0) - 2.0 * octave).abs() < 1e-5);
        assert!((p.split.preview_normalized(8000.0) - 3.0 * octave).abs() < 1e-5);
        assert!(octave > 0.2 && octave < 0.25, "октава втиснута в {octave} хода ручки");

        // Старый проект, где `f_x` стоял ниже 1 кГц: хост несёт нормализованное значение, и на новой
        // шкале оно разворачивается в нижний край — 1000 Гц. Пониже разделитель не опускается ни при
        // каких обстоятельствах (129 отводов держат крутизну только от 1 кГц, см. PARAMS.md).
        let bottom = p.split.preview_normalized(500.0);
        assert_eq!(bottom, 0.0);
        assert_eq!(p.split.preview_plain(bottom), 1000.0);
    }
}
