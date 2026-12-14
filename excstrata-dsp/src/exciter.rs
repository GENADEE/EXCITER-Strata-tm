//! Эксайтер с замкнутым контуром возбуждения ВЧ-полосы.
//!
//! Схема повторяет структуру блока **Excitation System** из Simscape Electrical (модель возбудителя DC
//! синхронной машины по IEEE Std 421.5-1992): измеритель с постоянной времени `TR`, регулятор `Ka/Ta`,
//! компенсатор ведущей задержки `TB/Tc`, возбудитель `Ke/Te`, обратная связь по производной `Kf/Tf`,
//! ограничения выхода регулятора `Efmin/Efmax` (верхний может быть переменным), вход `vstab` для
//! стабилизатора и начальные условия `Vt0/Vf0`. Полное соответствие блоков — в `ALGORITHM.md`.
//!
//! Главная идея переноса: в аудио-эсайтере величина возбуждения (`drive` у нелинейности) обычно —
//! ручка. Здесь её подбирает контур, удерживая наклон верхов (`Vt` = RMS полосы выше `f_x` минус RMS
//! середины 1–4 кГц) на уставке `vref`. Отсюда свойства, которые у обычного эсайтера приходится
//! выставлять руками: он не разгоняет сибилянты (страж по образцу PSS), не лезет, когда воздуха и так
//! хватает, и сбрасывает возбуждение, когда выходу не хватает запаса по пику.
//!
//! ```text
//! in ─► split (2× Butterworth HP на f_x) ─► h ─► oversample ─► tanh(g·h)·N ─► downsample ─► h_sat
//!  │                                                                                   │
//!  ├─► mid (1–4 кГц) ─► RMS ──────────────────────────────────────┐                   ▼
//!  └─► h + amount·(h_sat − h) ─► RMS (TR) ────────────────────────┴─► Vt ─► (vref−Vt) ─► Ka/Ta
//!                                                                                        │
//!                        Efmin/Efmax ◄── потолок по пиковому запасу ◄────────────────────┘
//!                                  │
//!                                  └─► 1/(1+sTe) ─► Vfd ─► g; та же Vfd через Kf/(1+sTf) обратно
//! ```

use crate::biquad::{butterworth_hp2, butterworth_lp2, Biquad, Coeffs};
use crate::filter1::{Lp1, LeadLag, Ring, RmsEnv};
use crate::firsplit::{self, Fir, Splitter};
use crate::oversample::Oversampler;
use crate::{from_db, to_db, MAX_CHUNK, OVERSAMPLE_FACTORS};

/// Середина, относительно которой считается наклон верхов (наша метрика `air_tilt`).
pub const MID_LO_HZ: f64 = 1000.0;
pub const MID_HI_HZ: f64 = 4000.0;
/// Полоса стража сибилянтов (`vstab`).
pub const SIB_LO_HZ: f64 = 5000.0;
pub const SIB_HI_HZ: f64 = 9000.0;
/// Короткая постоянная RMS-детектора: сглаживает квадрат сигнала до измерительной `TR`.
pub const ENV_FAST_MS: f64 = 5.0;
/// Скорость спада пикового детектора, секунды.
pub const PEAK_RELEASE_S: f64 = 0.05;
/// Постоянная, за которую ручки доезжают до нового положения внутри ядра, мс.
///
/// Ответ на «сделай регулировку плавнее» (12.12.2026). Хост выдаёт автоматизацию квантами раз в блок,
/// а без следящего звена каждый такой квант — это ступенька прямо в аудио-тракте: `Amount` и `Output`
/// умножаются на сигнал, `Air target` и порог стража входят в рассогласование регулятора, пределы
/// `Efmin`/`Efmax` и потолок обрезают `Vfd`. Ступенька в 0,5 дБ на границе блока — это щелчок, а
/// ступенька в 20 дБ по `Output` — щелчок уже на весь микс.
///
/// Сглаживается только то, что входит в сигнал или в рассогласование напрямую. Постоянные времени
/// (`TR`, `Ta`, `Te`, `Tf`, `Tc`/`TB`) и усиления (`Ka`, `Kf`) пересчитываются раз на блок как
/// коэффициенты фильтров: там ступенька меняет динамику контура, а не уровень, и гнать её через
/// следящее звено — значит пересчитывать экспоненты на каждый отсчёт.
///
/// Звено однополюсное и **не трогает установившийся режим**: `new()` и `reset()` ставят следящее звено
/// сразу на целевые значения, поэтому равновесие `уставка − Vt = 0,483·Vfd` из `ALGORITHM.md` от этой
/// правки не двигается вообще — меняется только форма перехода между положениями ручки.
pub const KNOB_FOLLOW_MS: f64 = 10.0;
/// Значение по умолчанию для `ExciterConfig::ceiling_gain`: на сколько дБ опускается `Efmax`
/// на каждый дБ, на который пик выхода выше потолка. В описании блока верхний предел регулятора
/// пропорционален напряжению статора (`Kp`); в децибельной области пропорциональность становится
/// вот этим усилением.
pub const HEADROOM_CEILING_GAIN: f64 = 4.0;
/// Значение по умолчанию для `ExciterConfig::ceiling_db`: пик, относительно которого считается
/// запас. −0,17 дБFS — это 0,98 линейной амплитуды, чуть ниже полного уровня.
pub const CEILING_DB: f64 = -0.17;
/// Постоянная нормировка насыщённой ветки: `h_sat = tanh(g·h) · N`.
///
/// Это «коэффициент обмотки» нашей машины, и он обязан быть **постоянным**. Раньше ветка нормировалась
/// на самое возбуждение (`tanh(g·h)/g`, то есть `N = 1/g`), и из-за этого её малосигнальное усиление было
/// ровно 1 при любом `Vfd`: поднять ВЧ контуром было нельзя, и весь контур крутил ручку впустую
/// (замер 27.11: Vfd +10,5…+11,6 дБ при потолке хоть +40 дБ, а наклон стоял на −10,31 дБ). С постоянным
/// `N` малосигнальное усиление ветки равно `g`, то есть на каждый дБ возбуждения ВЧ-полоса прибавляет
/// 1 дБ — ровно до тех пор, пока не начнётся насыщение. Открытая точка №1 в `HANDOFF.md`.
pub const SAT_NORM: f64 = 1.0;

/// Нелинейность «машины»: возбуждение `g` (в линейной амплитуде) входит внутрь `tanh`,
/// наружу — постоянная нормировка.
///
/// При `g = 1` (`Vfd = 0 дБ`) ветка прозрачна: `h_sat = h`, поэтому старт контура из «нулевого
/// возбуждения» ничего не меняет в звуке. При `g > 1` ветка усиливается и насыщается (это и есть
/// возбуждение). При `g < 1` (`Vfd < 0`, предел — `Efmin`) ветка глушится линейно: контур держит
/// уставку и с той стороны, где воздуха уже больше, чем нужно. `Efmin = 0 дБ` возвращает режим
/// «только добавляет». Скачок на `g = 1` есть только для горячих ВЧ-отсчётов (`tanh(h)` против `h`,
/// для пика 0,5 это 0,7 дБ) — это и есть момент, когда появляется насыщение.
#[inline]
fn saturate(h: f64, g: f64) -> f64 {
    if g > 1.0 {
        (h * g).tanh() * SAT_NORM
    } else {
        h * g
    }
}

/// Что разделитель добавляет к латентности: у КИХ-пары это её групповая задержка, у минимально-фазного
/// БИХ — ноль. Держимся за это место, потому что хост обязан получать честное число: и на байпасе
/// задержки тоже работают.
#[inline]
fn split_delay(cfg: &ExciterConfig) -> usize {
    match cfg.split {
        SplitKind::Fir => firsplit::DELAY,
        SplitKind::Iir { .. } => 0,
    }
}

/// Чем полоса возбуждения отделена от остального сигнала.
///
/// Заводской разделитель — [`SplitKind::Fir`]. БИХ оставлен не как «ещё одна ручка», а как измеримое
/// напоминание, почему аддитивная поправка не любит минимально-фазные фильтры: у него фаза ВЧ-ветки в
/// переходной полосе уходит на 360°, и `x + (h_sat - h)` местами гасит сам себя. Числа — в
/// `ALGORITHM.md`, тесты `boost_curve_has_no_cancellation_dip_at_the_default_split` (КИХ) и
/// `steep_split_does_cut_the_signal` (БИХ 48 дБ/окт).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitKind {
    /// Минимально-фазный: `sections` секций Butterworth 2-го порядка (24 дБ/окт на секцию).
    /// Латентности не добавляет, но фазу в переходной полосе портит.
    Iir { sections: usize },
    /// КИХ с линейной фазой, комплементарная пара `LP` / `z^-D - LP` (`module@firsplit`).
    /// Добавляет `firsplit::DELAY` отсчётов латентности.
    Fir,
}

/// Все числа контура — под теми же буквами, что в описании блока.
#[derive(Clone, Copy, Debug)]
pub struct ExciterConfig {
    /// `f_x`: частота, выше которой начинается возбуждение («Exciter from»).
    pub split_hz: f64,
    /// Разделитель полосы. Это не ручка, а проектное решение: у крутого минимально-фазного
    /// разделителя фаза ВЧ-ветки в полосе возбуждения переворачивается, и аддитивная поправка
    /// `x + (h_sat - h)` перестаёт складываться с сухим сигналом — вместо подъёма появляется вырез
    /// (-6,3 дБ на `f_x` при 48 дБ/окт и возбуждении +12 дБ). Плюс пологий срез роняет середину в
    /// ветку возбуждения (-19 дБ на 2 кГц при `f_x = 6 кГц`). Открытые точки №1 и №2 в `HANDOFF.md`.
    pub split: SplitKind,
    /// `vref`: целевой наклон верхов, дБ (полоса выше `f_x` минус середина 1–4 кГц).
    pub target_db: f64,
    /// 0..1: сколько возбуждённой ветки подмешивать.
    pub amount: f64,
    /// `Ka`: усиление регулятора, дБ на дБ.
    pub loop_gain: f64,
    /// `TR`: постоянная времени измерителя, мс.
    pub meas_ms: f64,
    /// `Ta`: постоянная времени регулятора, мс.
    pub reg_ms: f64,
    /// `Tc`: опережение компенсатора, мс.
    pub lead_ms: f64,
    /// `TB`: задержка компенсатора, мс.
    pub lag_ms: f64,
    /// `Te`: инерция возбудителя, мс.
    pub field_ms: f64,
    /// `Kf`: усиление обратной связи по производной.
    pub damp_gain: f64,
    /// `Tf`: постоянная времени обратной связи, мс.
    pub damp_ms: f64,
    /// `Efmin`/`Efmax`: пределы возбуждения, дБ.
    pub ef_min_db: f64,
    pub ef_max_db: f64,
    /// Переменный `Efmax` (образец — `Kp`): потолок следует за пиковым запасом выхода.
    pub headroom_link: bool,
    /// Потолок, относительно которого считается запас, дБFS (`CEILING_DB` по умолчанию).
    ///
    /// Это не «ручка громкости», а точка, откуда начинается защита: пик выше потолка — потолок
    /// возбуждения опускается. Почему это поле, а не константа: пропорциональная защита оставляет
    /// статическую ошибку, и потолок надо двигать, когда ошибку измерили (см. `ceiling_gain`).
    pub ceiling_db: f64,
    /// `Kp`: на сколько дБ опускается `Efmax` на каждый дБ сверх потолка.
    ///
    /// У пропорциональной защиты есть равновесная ошибка: контур останавливается там, где
    /// `Efmax - Vfd = Kp · (потолок - пик)`, то есть пик стоит на `(Efmax - Vfd)/Kp` дБ **выше**
    /// потолка. Замер по 12 трекам (27.11.2026): при `Kp = 4` и `Vfd` около +5 дБ пик выхода
    /// останавливался на +1,5 дБFS вместо потолка −0,17 дБFS — то есть защита есть, но она не
    /// держит уровень, а только не даёт ему разойтись.
    pub ceiling_gain: f64,
    /// `vstab`: страж сибилянтов.
    pub guard_on: bool,
    /// На сколько дБ полоса сибилянтов может быть громче середины, прежде чем страж начнёт снимать
    /// возбуждение 1:1 в дБ.
    pub guard_db: f64,
    /// Один из `OVERSAMPLE_FACTORS`.
    pub oversample: usize,
    /// Выходная подстройка, дБ.
    pub out_db: f64,
    /// A/B: возбуждение выключено, задержка остаётся (чтобы хост не менял латентность на лету).
    pub bypass: bool,
}

impl Default for ExciterConfig {
    fn default() -> Self {
        Self {
            split_hz: 6000.0,
            // КИХ с линейной фазой. Замер кривой подъёма (тест `print_boost_curve_for_both_split_orders`,
            // 27.11.2026): у БИХ при двух секциях (48 дБ/окт) и Vfd +12 дБ на 6 кГц вместо подъёма
            // получается -6,3 дБ — фаза ВЧ-ветки на f_x равна 180° при модуле 0,5, и аддитивная поправка
            // гасит сухой сигнал. КИХ-пара устроена так, что провалов нет по построению: подъём равен
            // 1 + amount·(g-1)·A_hp(f) ≥ 1 при любом f.
            split: SplitKind::Fir,
            // Уставка калибруется по собственному измерителю плагина, а не по внешней метрике.
            // Замер 27.11.2026 по 12 трекам разной природы (поп/данс, рок, хип-хоп, фолк, детская,
            // оркестровая, ТВ-джингл, эстрада, своя песня; по 60 с с 35% длины; тест
            // `calibrate_air_target_across_tracks`): естественный `Vt` при `f_x = 6 кГц` лежит от
            // -21,54 дБ (хип-хоп M I X 2) до -1,70 дБ (эстрада «Скажи»), медиана по трекам -9,73 дБ,
            // разброс 19,84 дБ. Замкнутый контур этот разброс и должен уменьшать:
            //   уставка -9,0 дБ -> разброс 9,90 дБ, Vfd по трекам +1,21 дБ (на медиане почти тихо),
            //                    на верхнем пределе 6,1% блоков;
            //   уставка -6,0 дБ -> разброс 10,47 дБ, Vfd +4,09 дБ, на пределе 9,8%, на дне 1,2%;
            //   уставка -3,0 дБ -> разброс 11,69 дБ, Vfd +6,83 дБ, на пределе 15,9%, внешняя метрика
            //                    air_tilt сдвигается в среднем на +3,12 дБ.
            // Взято -6,0 дБ: это середина, где контур ещё хозяин (9,8% блоков на пределе вместо 15,9%),
            // разброс между треками почти минимальный, и эффект слышен (на медианном треке
            // возбуждение +4 дБ, внешняя метрика ~+2 дБ). При -9 дБ плагин на медианном материале
            // почти молчит, при -3 дБ лезет в потолок на каждом втором ярком фрагменте.
            target_db: -6.0,
            amount: 0.5,
            loop_gain: 3.0,
            meas_ms: 20.0,
            reg_ms: 1.0,
            lead_ms: 0.0,
            lag_ms: 0.0,
            field_ms: 20.0,
            damp_gain: 0.15,
            damp_ms: 100.0,
            ef_min_db: -11.5,
            ef_max_db: 11.5,
            headroom_link: true,
            ceiling_db: CEILING_DB,
            ceiling_gain: HEADROOM_CEILING_GAIN,
            guard_on: true,
            // Порог стража — по замеру 27.11.2026 (тест `sweep_headroom_and_guard`, те же 12 треков):
            // полоса сибилянтов 5-9 кГц на настоящем материале обычно лежит НИЖЕ середины 1-4 кГц на
            // 8-15 дБ, и лишь на 1,1% блоков она оказывается выше середины хотя бы на 3 дБ. Со старым
            // порогом +12 дБ страж за 12 треков не сработал ни разу (0,0% блоков) — выключатель был
            // повешен на пустоту. С порогом +4 дБ он задевает 0,7% блоков: отдельные сибилянтные
            // всплески (максимум по материалу vs-vm = +11,9 дБ на детской «Малиновке»), а не весь тембр.
            guard_db: 4.0,
            oversample: 4,
            out_db: 0.0,
            bypass: false,
        }
    }
}

/// Что ядро отдаёт наружу; плагин публикует это в атомиках индикаторов.
#[derive(Clone, Copy, Debug, Default)]
pub struct ExciterStats {
    /// `Vfd`: сколько возбуждения контур дал сейчас, дБ (0 дБ = возбуждения нет).
    pub drive_db: f64,
    /// Измеренный наклон верхов, дБ.
    pub tilt_db: f64,
    /// Запас по пику, дБ (отрицательный — сглаженный пик выше потолка `ceiling_db`).
    pub headroom_db: f64,
    /// Сколько страж снял с возбуждения, дБ (0 = молчит).
    pub guard_db: f64,
    /// `vstab`-измерение до отсечки: полоса сибилянтов 5–9 кГц минус середина 1–4 кГц, дБ.
    /// Страж реагирует, когда это число больше `guard_db`; индикатор показывает именно его,
    /// иначе на материале, где страж молчит, непонятно, молчит он или просто не о чём говорить.
    pub sib_mid_db: f64,
    pub out_peak_db: f64,
}

#[derive(Clone, Debug)]
struct Channel {
    /// Разделитель для `SplitKind::Iir`: секции Butterworth 2-го порядка (по 24 дБ/окт).
    hp: [Biquad; 2],
    /// Разделитель для `SplitKind::Fir`: линия задержки КИХ. Коэффициенты общие (`Exciter::sp`).
    fir: Fir,
    mid_lp: Biquad,
    mid_hp: Biquad,
    sib_hp: Biquad,
    sib_lp: Biquad,
    env_h: RmsEnv,
    env_mid: RmsEnv,
    env_sib: RmsEnv,
    /// Компенсация задержки: `dly_x` догоняет и КИХ-разделитель, и каскад oversampling,
    /// `dly_h` — только каскад (в `h` задержка разделителя уже сидит).
    dly_x: Ring,
    dly_h: Ring,
}

/// Biquad с готовым набором коэффициентов.
#[inline]
fn bq(c: Coeffs) -> Biquad {
    let mut b = Biquad::new();
    b.set_coeffs(c);
    b
}

impl Channel {
    fn new(fs: f64, cfg: &ExciterConfig) -> Self {
        let hp = butterworth_hp2(cfg.split_hz, fs);
        let sections = match cfg.split {
            SplitKind::Iir { sections } => sections,
            SplitKind::Fir => 0,
        };
        let hp2 = if sections >= 2 { hp } else { Coeffs::BYPASS };
        Self {
            hp: [bq(hp), bq(hp2)],
            fir: Fir::new(),
            mid_lp: bq(butterworth_lp2(MID_HI_HZ, fs)),
            mid_hp: bq(butterworth_hp2(MID_LO_HZ, fs)),
            sib_hp: bq(butterworth_hp2(SIB_LO_HZ, fs)),
            sib_lp: bq(butterworth_lp2(SIB_HI_HZ, fs)),
            env_h: RmsEnv::new(ENV_FAST_MS, cfg.meas_ms, fs),
            env_mid: RmsEnv::new(ENV_FAST_MS, cfg.meas_ms, fs),
            env_sib: RmsEnv::new(3.0, cfg.meas_ms, fs),
            dly_x: Ring::new(0),
            dly_h: Ring::new(0),
        }
    }
}

/// Состояние самого контура (один возбудитель на пару каналов — как одна обмотка возбуждения на машину).
/// То, к чему звено ручек тянется внутри блока. Считается один раз на блок: `out_db` переводится в
/// линейное усиление через `exp()`, и делать это на каждый отсчёт значило бы добавить ~2,4 мс на
/// секунду аудио при 48 кГц — на фоне 46 мс/с всего тракта это уже заметно.
#[derive(Clone, Copy, Debug)]
struct Want {
    amount: f64,
    target_db: f64,
    guard_db: f64,
    ceiling_db: f64,
    ceiling_gain: f64,
    ef_min_db: f64,
    ef_max_db: f64,
    out_gain: f64,
}

impl Want {
    fn of(cfg: &ExciterConfig) -> Self {
        Self {
            amount: cfg.amount.clamp(0.0, 1.0),
            target_db: cfg.target_db,
            guard_db: cfg.guard_db,
            ceiling_db: cfg.ceiling_db,
            ceiling_gain: cfg.ceiling_gain,
            ef_min_db: cfg.ef_min_db,
            ef_max_db: cfg.ef_max_db,
            out_gain: from_db(cfg.out_db),
        }
    }
}

/// Следящее звено для ручек, которые входят в сигнал или в рассогласование (см. [`KNOB_FOLLOW_MS`]).
///
/// Значения — уже в тех единицах, в которых их хочет тракт: `amount` 0..1, `out_gain` линейная.
#[derive(Clone, Copy, Debug)]
struct Follow(Want);

impl Follow {
    /// Следящее звено сразу на целевых значениях конфига: старт и сброс не должны давать переходный
    /// процесс, иначе каждое `reset()` выглядело бы как плавно наехавший эффект.
    fn snap(cfg: &ExciterConfig) -> Self {
        Self(Want::of(cfg))
    }

    /// Один отсчёт: каждое значение тянется к цели с постоянной [`KNOB_FOLLOW_MS`].
    #[inline]
    fn step(&mut self, want: &Want, alpha: f64) {
        let f = &mut self.0;
        f.amount += alpha * (want.amount - f.amount);
        f.target_db += alpha * (want.target_db - f.target_db);
        f.guard_db += alpha * (want.guard_db - f.guard_db);
        f.ceiling_db += alpha * (want.ceiling_db - f.ceiling_db);
        f.ceiling_gain += alpha * (want.ceiling_gain - f.ceiling_gain);
        f.ef_min_db += alpha * (want.ef_min_db - f.ef_min_db);
        f.ef_max_db += alpha * (want.ef_max_db - f.ef_max_db);
        f.out_gain += alpha * (want.out_gain - f.out_gain);
    }
}

#[derive(Clone, Debug)]
struct LoopState {
    reg: Lp1,
    lead: LeadLag,
    field: Lp1,
    dfb: Lp1,
    damp: f64,
    vfd_db: f64,
    g_now: f64,
    peak_out: f64,
    tilt_last: f64,
    guard_last: f64,
    hr_last: f64,
    sib_mid_last: f64,
}

pub struct Exciter {
    fs: f64,
    ch: [Channel; 2],
    lp: LoopState,
    /// Разделитель полосы: один на пару каналов, как один возбудитель на машину.
    sp: Splitter,
    os: Oversampler,
    h_buf: [Vec<f64>; 2],
    g_buf: Vec<f64>,
    /// Сглаженные на каждый отсчёт `amount` и выходное усиление: их использует и измеритель (проход 1),
    /// и сборка (проход 2), поэтому значение одного отсчёта обязано быть одним и тем же числом.
    amt_buf: Vec<f64>,
    gain_buf: Vec<f64>,
    os_buf: Vec<f64>,
    sat_buf: Vec<f64>,
    /// Следящее звено ручек и его шаг на один отсчёт (зависит только от `fs`).
    follow: Follow,
    follow_alpha: f64,
    peak_decay: f64,
    /// Задержка каскада oversampling: ровно столько нужно догнать в `h`.
    os_latency: usize,
    /// Полная латентность плагина: `os_latency` плюс задержка разделителя.
    latency: usize,
    cfg: ExciterConfig,
}

impl Exciter {
    pub fn new(fs: f64, cfg: &ExciterConfig) -> Self {
        let fs = if fs.is_finite() && fs > 0.0 { fs } else { 48_000.0 };
        let mut s = Self {
            fs,
            ch: [Channel::new(fs, cfg), Channel::new(fs, cfg)],
            lp: LoopState {
                reg: Lp1::new(cfg.loop_gain, cfg.reg_ms, fs),
                lead: LeadLag::new(cfg.lead_ms, cfg.lag_ms, fs),
                field: Lp1::new(1.0, cfg.field_ms, fs),
                dfb: Lp1::new(cfg.damp_gain, cfg.damp_ms, fs),
                damp: 0.0,
                vfd_db: 0.0,
                g_now: 1.0,
                peak_out: 0.0,
                tilt_last: cfg.target_db,
                guard_last: 0.0,
                hr_last: 0.0,
                sib_mid_last: 0.0,
            },
            sp: Splitter::new(cfg.split_hz, fs),
            os: Oversampler::new(2, MAX_CHUNK),
            h_buf: [vec![0.0; MAX_CHUNK], vec![0.0; MAX_CHUNK]],
            g_buf: vec![1.0; MAX_CHUNK],
            amt_buf: vec![cfg.amount.clamp(0.0, 1.0); MAX_CHUNK],
            gain_buf: vec![from_db(cfg.out_db); MAX_CHUNK],
            os_buf: vec![0.0; MAX_CHUNK * 32],
            sat_buf: vec![0.0; MAX_CHUNK],
            follow: Follow::snap(cfg),
            follow_alpha: 1.0 - (-1.0 / (fs * KNOB_FOLLOW_MS * 1e-3)).exp(),
            peak_decay: (-1.0 / (fs * PEAK_RELEASE_S)).exp(),
            os_latency: 0,
            latency: 0,
            cfg: *cfg,
        };
        s.set_config(cfg);
        s.reset(cfg);
        s
    }

    /// Пересчитывает коэффициенты и, если сменился фактор или разделитель, перестраивает задержки.
    /// Делает это раз на блок, поэтому автоматизация ручки работает без щелчков и без аллокаций в
    /// траке (аллокация одна, только когда реально сменилась длина задержки).
    pub fn set_config(&mut self, cfg: &ExciterConfig) {
        self.cfg = *cfg;
        let fs = self.fs;

        let want = OVERSAMPLE_FACTORS
            .iter()
            .min_by_key(|v| (**v as i64 - cfg.oversample.max(1) as i64).abs())
            .copied()
            .unwrap_or(1);
        if self.os.factor() != want {
            self.os.set_factor(want);
        }
        // Разделитель едет перед каскадом, поэтому его задержка суммируется с задержкой каскада,
        // а в `h` она уже учтена — там компенсировать надо только каскад.
        let os_latency = self.os.delay_samples();
        let total = os_latency + split_delay(cfg);
        if total != self.latency || os_latency != self.os_latency {
            self.os_latency = os_latency;
            self.latency = total;
            for c in 0..2 {
                self.ch[c].dly_x.set_delay(total);
                self.ch[c].dly_h.set_delay(os_latency);
            }
        }
        self.sp.set_split(cfg.split_hz, fs);

        let hp = butterworth_hp2(cfg.split_hz, fs);
        let hp2 = match cfg.split {
            SplitKind::Iir { sections } if sections >= 2 => hp,
            _ => Coeffs::BYPASS,
        };
        let mid_lp = butterworth_lp2(MID_HI_HZ, fs);
        let mid_hp = butterworth_hp2(MID_LO_HZ, fs);
        let sib_hp = butterworth_hp2(SIB_LO_HZ, fs);
        let sib_lp = butterworth_lp2(SIB_HI_HZ, fs);
        for c in 0..2 {
            let ch = &mut self.ch[c];
            ch.hp[0].set_coeffs(hp);
            ch.hp[1].set_coeffs(hp2);
            ch.mid_lp.set_coeffs(mid_lp);
            ch.mid_hp.set_coeffs(mid_hp);
            ch.sib_hp.set_coeffs(sib_hp);
            ch.sib_lp.set_coeffs(sib_lp);
            ch.env_h.set_times(ENV_FAST_MS, cfg.meas_ms, fs);
            ch.env_mid.set_times(ENV_FAST_MS, cfg.meas_ms, fs);
            ch.env_sib.set_times(3.0, cfg.meas_ms, fs);
        }

        self.lp.reg.set(cfg.loop_gain, cfg.reg_ms, fs);
        self.lp.lead.set(cfg.lead_ms, cfg.lag_ms, fs);
        self.lp.field.set(1.0, cfg.field_ms, fs);
        self.lp.dfb.set(cfg.damp_gain, cfg.damp_ms, fs);
        self.peak_decay = (-1.0 / (fs * PEAK_RELEASE_S)).exp();
        // Следящее звено тут НЕ трогается: переставленная ручка обязана доехать до нового положения
        // за KNOB_FOLLOW_MS, а не перепрыгнуть его на границе блока.
    }

    /// Сброс состояний. Начальные условия (`Vt0`/`Vf0` в описании блока) мы извне не загружаем: контур
    /// стартует с нулевым возбуждением (`Vfd = 0 дБ`, то есть `g = 1`, нелинейность прозрачна) и
    /// выходит на режим за несколько `TR`. На тишине измеритель не даёт рассогласования, так что
    /// возбуждение остаётся нулевым.
    pub fn reset(&mut self, cfg: &ExciterConfig) {
        for c in 0..2 {
            let ch = &mut self.ch[c];
            for b in ch.hp.iter_mut() {
                b.reset();
            }
            ch.fir.reset();
            ch.mid_lp.reset();
            ch.mid_hp.reset();
            ch.sib_hp.reset();
            ch.sib_lp.reset();
            ch.env_h.reset();
            ch.env_mid.reset();
            ch.env_sib.reset();
            ch.dly_x.reset();
            ch.dly_h.reset();
        }
        self.os.reset();
        // Сброс — это старт с нуля, а не движение ручки: коэффициенты разделителя сразу становятся
        // целевыми, переходного процесса кроссфейда тут быть не должно.
        self.sp.snap();
        let lp = &mut self.lp;
        lp.reg.reset();
        lp.lead.reset();
        lp.field.reset();
        lp.dfb.reset();
        lp.damp = 0.0;
        lp.vfd_db = 0.0;
        lp.g_now = 1.0;
        lp.peak_out = 0.0;
        lp.tilt_last = cfg.target_db;
        lp.guard_last = 0.0;
        lp.hr_last = 0.0;
        lp.sib_mid_last = 0.0;
        // Следящее звено тоже стартует с целевых значений: сброс — это начало работы, а не движение
        // ручки, и плавного «наезжающего» эффекта тут быть не должно.
        self.follow = Follow::snap(cfg);
        for v in self.amt_buf.iter_mut() {
            *v = self.follow.0.amount;
        }
        for v in self.gain_buf.iter_mut() {
            *v = self.follow.0.out_gain;
        }
        for v in self.g_buf.iter_mut() {
            *v = 1.0;
        }
    }

    #[inline]
    pub fn latency_samples(&self) -> usize {
        self.latency
    }

    #[inline]
    pub fn factor(&self) -> usize {
        self.os.factor()
    }

    #[inline]
    pub fn config(&self) -> ExciterConfig {
        self.cfg
    }

    /// Один блок. `l`/`r` короче или равны [`MAX_CHUNK`]; блоки длиннее режет вызывающий.
    pub fn process(
        &mut self,
        l: &mut [f32],
        r: &mut [f32],
        cfg: &ExciterConfig,
        stats: &mut ExciterStats,
    ) {
        self.set_config(cfg);
        let n = l.len().min(r.len());
        debug_assert!(n <= MAX_CHUNK);
        if n == 0 {
            return;
        }

        let Exciter {
            fs: _,
            ch: chans,
            lp,
            sp,
            os,
            h_buf,
            g_buf,
            amt_buf,
            gain_buf,
            os_buf,
            sat_buf,
            follow,
            follow_alpha,
            peak_decay,
            os_latency: _,
            latency: _,
            cfg: _,
        } = self;
        let alpha = *follow_alpha;
        let want = Want::of(cfg);
        // Ветка возбуждения выключается, только когда и ручка, и следящее за ней звено уже в нуле:
        // иначе на «Amount -> 0» обрыв слышен как щелчок, потому что недоигранный спад просто бросают.
        let active = !cfg.bypass && (want.amount > 1e-6 || follow.0.amount > 1e-6);
        let fir_split = matches!(cfg.split, SplitKind::Fir);

        // ---- проход 1: разделитель, измерители и сам контур ----
        for i in 0..n {
            // Ручки следят за собой: измеритель, тракт и рассогласование видят одно и то же сглаженное
            // значение этого отсчёта (см. [`KNOB_FOLLOW_MS`]).
            follow.step(&want, alpha);
            let Follow(f) = *follow;
            amt_buf[i] = f.amount;
            gain_buf[i] = f.out_gain;

            // Коэффициенты разделителя общие на оба канала, поэтому и шаг сглаживания — один на
            // отсчёт, а не на канал.
            sp.advance();
            let b = sp.coeffs();
            let win = sp.window();
            let mut vt = 0.0;
            let mut vm = 0.0;
            let mut vs = 0.0;
            for c in 0..2 {
                let x = if c == 0 { l[i] as f64 } else { r[i] as f64 };
                let ch = &mut chans[c];
                let h = if fir_split {
                    ch.fir.run(x, b, win).1
                } else {
                    let h1 = ch.hp[0].process(x);
                    ch.hp[1].process(h1)
                };
                let mid = ch.mid_hp.process(ch.mid_lp.process(x));
                let sib = ch.sib_lp.process(ch.sib_hp.process(x));

                // Измеритель видит ту же нелинейность, что и аудио-тракт, но без антиалиасного фильтра
                // каскада: расхождение только выше Никста, а контуру нужен уровень в слышимой полосе.
                let h_sat = saturate(h, lp.g_now);
                // «Терминальное напряжение» — ВЧ уже с учётом Amount, то есть то, что реально слышно.
                ch.env_h.step(h + f.amount * (h_sat - h));
                ch.env_mid.step(mid);
                ch.env_sib.step(sib);
                vt += ch.env_h.db();
                vm += ch.env_mid.db();
                vs += ch.env_sib.db();
                h_buf[c][i] = h;
            }
            let vt = vt * 0.5;
            let vm = vm * 0.5;
            let vs = vs * 0.5;
            let tilt = vt - vm;
            // Что видит страж до всякой отсечки: насколько полоса сибилянтов выше середины.
            lp.sib_mid_last = vs - vm;

            // vstab: сигнал стабилизатора. Полоса сибилянтов выше середины больше чем на guard_db —
            // страж снимает ровно столько же, сколько вылезло (1:1 в дБ).
            let vstab = if cfg.guard_on { -(vs - vm - f.guard_db).max(0.0) } else { 0.0 };

            // Сумматор регулятора. На тишине измерителя нет — рассогласования тоже нет.
            let e = if vm <= crate::FLOOR_DB + 1.0 {
                0.0
            } else {
                f.target_db - tilt - lp.damp + vstab
            };
            let ef = lp.lead.step(lp.reg.step(e));

            // Переменный верхний предел: пик выхода выше 0,98 — потолок возбуждения опускается.
            let hr = f.ceiling_db - to_db(lp.peak_out);
            let ceiling = if cfg.headroom_link {
                (f.ef_max_db + f.ceiling_gain * hr.min(0.0)).max(f.ef_min_db)
            } else {
                f.ef_max_db
            };
            let ef = ef.clamp(f.ef_min_db, ceiling);

            // Возбудитель: Vfd = ef / (1 + sTe). Та же Vfd возвращается через Kf/(1+sTf).
            lp.vfd_db = lp.field.step(ef);
            lp.damp = lp.dfb.step(lp.vfd_db);
            lp.g_now = from_db(lp.vfd_db);
            g_buf[i] = lp.g_now;
            lp.tilt_last = tilt;
            lp.guard_last = vstab;
            lp.hr_last = hr;
        }

        // ---- проход 2: нелинейность на oversampled-скорости и сборка ----
        let factor = os.factor();
        for c in 0..2 {
            let ch = &mut chans[c];
            if active {
                let m = os.upsample_into(c, &h_buf[c][..n], &mut os_buf[..n * factor]);
                for k in 0..m {
                    os_buf[k] = saturate(os_buf[k], g_buf[k / factor]);
                }
                os.downsample_into(c, &os_buf[..m], &mut sat_buf[..n]);
            }
            let src: &mut [f32] = if c == 0 { &mut l[..n] } else { &mut r[..n] };
            for i in 0..n {
                let x = src[i] as f64;
                let xd = ch.dly_x.step(x);
                let hd = ch.dly_h.step(h_buf[c][i]);
                let y = if active { xd + amt_buf[i] * (sat_buf[i] - hd) } else { xd };
                let y = y * gain_buf[i];
                src[i] = y as f32;
                lp.peak_out *= *peak_decay;
                let a = y.abs();
                if a > lp.peak_out {
                    lp.peak_out = a;
                }
            }
        }

        stats.drive_db = lp.vfd_db;
        stats.tilt_db = lp.tilt_last;
        stats.headroom_db = lp.hr_last;
        stats.guard_db = lp.guard_last;
        stats.sib_mid_db = lp.sib_mid_last;
        stats.out_peak_db = to_db(lp.peak_out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    const FS: f64 = 48_000.0;

    /// Амплитуда синусоиды на частоте `f` по Goertzel: точно, без окна и без Уэлча.
    fn goertzel(x: &[f64], f: f64, fs: f64) -> f64 {
        let w = 2.0 * PI * f / fs;
        let c = 2.0 * w.cos();
        let (mut s1, mut s2) = (0.0f64, 0.0f64);
        for &v in x {
            let s = v + c * s1 - s2;
            s2 = s1;
            s1 = s;
        }
        (s1 * s1 + s2 * s2 - c * s1 * s2).max(0.0).sqrt() / (x.len() as f64 * 0.5)
    }

    fn tone(f: f64, amp: f64, n: usize, fs: f64) -> Vec<f64> {
        (0..n).map(|i| amp * (2.0 * PI * f * i as f64 / fs).sin()).collect()
    }

    /// Добавляет синусоиду в уже существующий сигнал (не создаёт новый вектор на каждый отсчёт).
    fn add_tone(x: &mut [f64], f: f64, amp: f64, fs: f64) {
        for (i, v) in x.iter_mut().enumerate() {
            *v += amp * (2.0 * PI * f * i as f64 / fs).sin();
        }
    }

    fn run(cfg: &ExciterConfig, input: &[f64]) -> (Vec<f64>, ExciterStats) {
        let mut d = Exciter::new(FS, cfg);
        let mut st = ExciterStats::default();
        let mut l = vec![0.0f32; input.len()];
        let mut r = vec![0.0f32; input.len()];
        for i in 0..input.len() {
            l[i] = input[i] as f32;
            r[i] = input[i] as f32;
        }
        let mut i = 0;
        while i < input.len() {
            let m = (input.len() - i).min(MAX_CHUNK);
            d.process(&mut l[i..i + m], &mut r[i..i + m], cfg, &mut st);
            i += m;
        }
        (l.iter().map(|v| *v as f64).collect(), st)
    }

    fn cfg_with(target_db: f64) -> ExciterConfig {
        ExciterConfig {
            target_db,
            amount: 1.0,
            oversample: 4,
            guard_on: false,
            headroom_link: false,
            ..ExciterConfig::default()
        }
    }

    /// Хвост сигнала, после которого переходные процессы контура уже закончились.
    fn tail(x: &[f64], fs: f64, seconds: f64) -> &[f64] {
        let keep = (fs * seconds) as usize;
        &x[x.len().saturating_sub(keep)..]
    }

    #[test]
    fn zero_drive_leaves_the_signal_untouched_and_delayed() {
        // Нулевое возбуждение: `Efmin = Efmax = 0` -> `Vfd == 0` -> `g == 1` -> нелинейность прозрачна.
        // Задержка каскада oversampling при этом остаётся: хост не должен двигать таймлайн на A/B.
        let mut cfg = cfg_with(-60.0);
        cfg.oversample = 4;
        cfg.ef_min_db = 0.0;
        cfg.ef_max_db = 0.0;
        let n = (FS * 1.0) as usize;
        let mut input = tone(2000.0, 0.15, n, FS);
        add_tone(&mut input, 10_000.0, 0.05, FS);
        let (out, st) = run(&cfg, &input);
        assert!(st.drive_db.abs() <= 0.01, "Vfd = {} дБ, ожидалось 0", st.drive_db);
        let d = 96 + firsplit::DELAY; // каскад 4x при k = 32: 64 + 32, плюс групповая задержка КИХ
        let t = tail(&out, FS, 0.2);
        let base = tail(&input, FS, 0.2);
        let mut worst = 0.0f64;
        for i in d..t.len() {
            worst = worst.max((t[i] - base[i - d]).abs());
        }
        assert!(worst < 1e-5, "прозрачный тракт не совпал с входом: max diff {worst}");
    }

    #[test]
    fn drive_adds_in_band_harmonics_of_the_high_band() {
        // 7 кГц + 9,5 кГц: чётная нелинейность tanh (нечётная функция) даёт 3f и 2f2-f1 — обе внутри
        // полосы выше 6 кГц.
        let mut cfg = cfg_with(6.0);
        cfg.loop_gain = 3.0;
        let n = (FS * 1.5) as usize;
        let mut input = tone(2000.0, 0.15, n, FS);
        add_tone(&mut input, 7000.0, 0.1, FS);
        add_tone(&mut input, 9500.0, 0.1, FS);
        let (out, st) = run(&cfg, &input);
        assert!(st.drive_db > 3.0, "контур не поднял возбуждение: {}", st.drive_db);
        let t = tail(&out, FS, 0.5);
        let ref10 = goertzel(t, 7000.0, FS);
        let h21 = goertzel(t, 21_000.0, FS);
        let im12 = goertzel(t, 12_000.0, FS);
        assert!(h21 > ref10 * 1e-4, "нет 3-й гармоники 7 кГц: {h21} против {ref10}");
        assert!(im12 > ref10 * 1e-4, "нет комбинации 2*9500-7000: {im12} против {ref10}");
    }

    /// Насколько каскад oversampling давит фолдинг 30 -> 18 кГц при сильном возбуждении. Тон один,
    /// чтобы в 18 кГц не прилетел честный комбинационный продукт (`2*10 - 2`): с 2 кГц в сигнале он
    /// даёт на 18 кГц -40,3 дБн и при 2x, и при 8x, и маскирует алиасинг. Числа нужны для порогов в
    /// `oversampling_removes_the_alias_products`.
    #[test]
    #[ignore]
    fn print_alias_suppression_of_the_cascade() {
        let n = (FS * 1.0) as usize;
        let input = tone(10_000.0, 0.3, n, FS);
        for os in [1usize, 2, 4, 8] {
            let mut c = cfg_with(20.0);
            c.oversample = os;
            c.ef_min_db = 12.0;
            c.ef_max_db = 12.0;
            let (out, st) = run(&c, &input);
            let t = tail(&out, FS, 0.3);
            let base = goertzel(&t, 10_000.0, FS);
            let alias = goertzel(&t, 18_000.0, FS);
            println!(
                "oversample {os}x: Vfd {:+.2} дБ, 10 кГц {:+.1} дБ, 18 кГц {:+.1} дБ, {:+.1} дБн",
                st.drive_db,
                to_db(base),
                to_db(alias),
                to_db(alias / base)
            );
        }
    }

    #[test]
    fn oversampling_removes_the_alias_products() {
        // 10 кГц при запертом возбуждении +12 дБ: 3-я гармоника 30 кГц без oversampling складывается
        // в 18 кГц (-40,4 дБн), каскад 2x и выше снимает её до числого пола (-164 дБн).
        // Тон один: с 2 кГц в сигнале на 18 кГц прилетает честный продукт 2*10-2 (-40,3 дБн), он стоит
        // при любом oversampling и маскирует алиасинг.
        let n = (FS * 1.0) as usize;
        let input = tone(10_000.0, 0.3, n, FS);
        let mut a = cfg_with(20.0);
        a.oversample = 1;
        a.ef_min_db = 12.0;
        a.ef_max_db = 12.0;
        let mut b = cfg_with(20.0);
        b.oversample = 4;
        b.ef_min_db = 12.0;
        b.ef_max_db = 12.0;
        let (out1, st1) = run(&a, &input);
        let (out4, st4) = run(&b, &input);
        assert!(
            (st1.drive_db - 12.0).abs() < 0.2 && (st4.drive_db - 12.0).abs() < 0.2,
            "возбуждение не заперто: {:+.2} и {:+.2} дБ",
            st1.drive_db,
            st4.drive_db
        );
        let t1 = tail(&out1, FS, 0.3);
        let t4 = tail(&out4, FS, 0.3);
        let base1 = goertzel(&t1, 10_000.0, FS);
        let alias1 = goertzel(&t1, 18_000.0, FS);
        let alias4 = goertzel(&t4, 18_000.0, FS);
        assert!(alias1 > base1 * 0.01, "без oversampling должен был появиться фолдинг 30->18 кГц: {alias1}");
        assert!(alias4 < base1 * 1e-3, "oversampling 4x не подавил фолдинг: {alias4} против {base1}");
        assert!(
            alias1 / alias4.max(1e-12) > 30.0,
            "каскад 4x должен снимать фолдинг не меньше 30 дБ: {alias1} -> {alias4}"
        );
    }

    /// Подъём ВЧ на данной частоте при запертом возбуждении: контур разомкнут (`Efmin = Efmax = Vfd`),
    /// чтобы измерять «растение», а не работу регулятора.
    fn boost_at(f: f64, split: SplitKind, drive_db: f64) -> f64 {
        let n = (FS * 0.75) as usize;
        let mut input = tone(2000.0, 0.15, n, FS);
        add_tone(&mut input, f, 0.05, FS);
        let base = ExciterConfig {
            amount: 1.0,
            oversample: 4,
            guard_on: false,
            headroom_link: false,
            split,
            ..ExciterConfig::default()
        };
        let off = ExciterConfig { ef_min_db: 0.0, ef_max_db: 0.0, ..base };
        let on = ExciterConfig { ef_min_db: drive_db, ef_max_db: drive_db, ..base };
        let (out_off, _) = run(&off, &input);
        let (out_on, st) = run(&on, &input);
        assert!(
            (st.drive_db - drive_db).abs() < 0.2,
            "возбуждение не заперто: {:+.2} дБ",
            st.drive_db
        );
        let t_off = tail(&out_off, FS, 0.4);
        let t_on = tail(&out_on, FS, 0.4);
        to_db(goertzel(&t_on, f, FS) / goertzel(&t_off, f, FS).max(1e-12))
    }

    /// Полная кривая подъёма для всех разделителей. Нужна не для проверки, а чтобы видеть числами,
    /// где аддитивная поправка начинает спорить с сухим сигналом по фазе.
    #[test]
    #[ignore]
    fn print_boost_curve_for_both_split_orders() {
        let kinds = [
            ("БИХ 24 дБ/окт", SplitKind::Iir { sections: 1 }),
            ("БИХ 48 дБ/окт", SplitKind::Iir { sections: 2 }),
            ("КИХ линейно-фазный", SplitKind::Fir),
        ];
        for (name, split) in kinds {
            for drive in [6.0f64, 12.0, 20.0] {
                let mut line = format!("{name}, Vfd {drive:+.1} дБ:");
                for f in [3000.0, 4000.0, 5000.0, 6000.0, 7000.0, 8000.0, 10_000.0, 12_000.0, 16_000.0, 20_000.0] {
                    line.push_str(&format!(" {:>4.1}к: {:+5.1}", f / 1000.0, boost_at(f, split, drive)));
                }
                println!("{line}");
            }
        }
    }

    /// Кривая подъёма заводского разделителя не должна содержать провалов вообще: поправка
    /// `x + amount·(h_sat - h)` складывается с сухим сигналом, и если ВЧ-ветка в полосе перевёрнута
    /// по фазе, подъём превращается в вырез. У комплементарной КИХ-пары подъём равен
    /// `1 + amount·(g-1)·A_hp(f)`, то есть не меньше единицы при `g > 1` на любой частоте.
    #[test]
    fn boost_curve_has_no_cancellation_dip_at_the_default_split() {
        let drive = 12.0;
        let split = ExciterConfig::default().split;
        let fx = ExciterConfig::default().split_hz;
        assert!(matches!(split, SplitKind::Fir), "тест про заводской разделитель");

        // Выше f_x: подъём не меньше половины возбуждения.
        let mut worst = 100.0f64;
        let mut worst_f = 0.0f64;
        for f in [6000.0, 7000.0, 8000.0, 10_000.0, 12_000.0, 16_000.0, 20_000.0] {
            let b = boost_at(f, split, drive);
            if b < worst {
                worst = b;
                worst_f = f;
            }
        }
        assert!(
            worst >= 0.5 * drive,
            "разделитель {split:?}: на {worst_f:.0} Гц подъём всего {worst:+.1} дБ из {drive:+.1} дБ"
        );

        // Ниже f_x и в переходной полосе: поправка обязана вести себя как ноль, а не как вырез.
        let mut dip = 0.0f64;
        let mut dip_f = 0.0f64;
        for f in [1000.0, 2000.0, 3000.0, 4000.0, 5000.0] {
            let b = boost_at(f, split, drive);
            if b < dip {
                dip = b;
                dip_f = f;
            }
        }
        assert!(
            dip > -0.3,
            "провал {dip:+.1} дБ на {dip_f:.0} Гц при возбуждении {drive:+.1} дБ (f_x = {fx:.0} Гц)"
        );
    }

    /// Тот же замер для минимально-фазного разделителя 48 дБ/окт — чтобы вывод выше не выглядел
    /// случайностью: у него в полосе есть частота, где поправка гасит сухой сигнал.
    #[test]
    fn steep_split_does_cut_the_signal() {
        let drive = 12.0;
        let mut worst = 100.0f64;
        let mut worst_f = 0.0f64;
        for f in [5000.0, 6000.0, 7000.0] {
            let b = boost_at(f, SplitKind::Iir { sections: 2 }, drive);
            if b < worst {
                worst = b;
                worst_f = f;
            }
        }
        assert!(
            worst < -0.25 * drive,
            "ожидали вырез у разделителя 4-го порядка, а получили минимум {worst:+.1} дБ на {worst_f:.0} Гц"
        );
    }

    #[test]
    fn loop_pegs_at_the_limits_when_the_target_is_unreachable() {
        // Рассогласование заведомо больше обоих пределов возбуждения: контур стоит то на потолке, то
        // на полу. Теперь это именно пределы возбуждения, а не отсутствие усиления у «растения».
        let n = (FS * 1.5) as usize;
        let mut input = tone(2000.0, 0.15, n, FS);
        add_tone(&mut input, 10_000.0, 0.002, FS);

        let up = cfg_with(30.0);
        let (_out, st) = run(&up, &input);
        assert!(
            st.drive_db > up.ef_max_db - 0.5,
            "контур не упёрся в Efmax: {:+.2} дБ при {:+.1} дБ",
            st.drive_db,
            up.ef_max_db
        );

        let down = cfg_with(-60.0);
        let (_out, st) = run(&down, &input);
        assert!(
            st.drive_db < down.ef_min_db + 0.5,
            "контур не упёрся в Efmin: {:+.2} дБ при {:+.1} дБ",
            st.drive_db,
            down.ef_min_db
        );
    }

    /// Нижняя половина диапазона возбуждения рабочая: если воздуха больше, чем просит уставка, контур
    /// глушит ВЧ-ветку (линейно, без насыщения) до `Efmin`. До постоянной нормировки `g < 1` ни на что
    /// не влияло, и уставка для яркого материала была недостижима в другую сторону.
    #[test]
    fn closed_loop_trims_the_high_band_when_the_mix_is_brighter_than_the_target() {
        let n = (FS * 1.5) as usize;
        let mut input = tone(2000.0, 0.15, n, FS);
        add_tone(&mut input, 12_000.0, 0.05, FS);
        let base_cfg = ExciterConfig {
            amount: 1.0,
            oversample: 4,
            guard_on: false,
            headroom_link: false,
            ..ExciterConfig::default()
        };
        let off = ExciterConfig { target_db: -60.0, ef_min_db: 0.0, ef_max_db: 0.0, ..base_cfg };
        let (out_off, st_off) = run(&off, &input);
        assert!(st_off.drive_db.abs() < 0.01, "на запертом возбуждении Vfd = {}", st_off.drive_db);

        let cfg = ExciterConfig { target_db: -30.0, ..base_cfg };
        let (out, st) = run(&cfg, &input);
        assert!(st.drive_db < -1.0, "контур не стал глушить ВЧ: Vfd = {:+.2} дБ", st.drive_db);
        assert!(st.drive_db > cfg.ef_min_db - 0.01, "Vfd ниже Efmin: {:+.2} дБ", st.drive_db);
        let t_off = tail(&out_off, FS, 0.3);
        let t = tail(&out, FS, 0.3);
        let hi = to_db(goertzel(&t, 12_000.0, FS) / goertzel(&t_off, 12_000.0, FS));
        assert!(hi < -1.0, "ВЧ-полоса не опустилась: {hi:+.2} дБ при Vfd {:+.2} дБ", st.drive_db);
        let mid = to_db(goertzel(&t, 2000.0, FS) / goertzel(&t_off, 2000.0, FS));
        assert!(mid.abs() < 1.5, "середина поехала на {mid:+.2} дБ");
    }

    /// Усиление «растения» (открытая точка №1). Пока ветка не насытилась, +1 дБ возбуждения даёт почти
    /// +1 дБ в ВЧ-полосе. Со старой нормировкой `tanh(g·h)/g` этот прирост был нулевым при любом
    /// возбуждении — контур крутил ручку впустую.
    #[test]
    fn drive_raises_the_high_band_about_one_dB_per_dB_while_linear() {
        let n = (FS * 1.0) as usize;
        let mut input = tone(2000.0, 0.15, n, FS);
        add_tone(&mut input, 12_000.0, 0.02, FS);
        let base_cfg = ExciterConfig {
            amount: 1.0,
            ef_max_db: 12.0,
            oversample: 4,
            guard_on: false,
            headroom_link: false,
            ..ExciterConfig::default()
        };
        let off = ExciterConfig { target_db: -60.0, ef_min_db: 0.0, ef_max_db: 0.0, ..base_cfg };
        let (out_off, st_off) = run(&off, &input);
        assert!(st_off.drive_db.abs() < 0.01, "на нулевом возбуждении Vfd = {}", st_off.drive_db);
        let t_off = tail(&out_off, FS, 0.3);
        let hi_off = goertzel(&t_off, 12_000.0, FS);
        let mid_off = goertzel(&t_off, 2000.0, FS);

        for ef_max in [6.0f64, 12.0] {
            let cfg = ExciterConfig { target_db: 60.0, ef_max_db: ef_max, ..base_cfg };
            let (out, st) = run(&cfg, &input);
            assert!(
                (st.drive_db - ef_max).abs() < 0.3,
                "Vfd = {:+.2} дБ при потолке {:+.1} дБ",
                st.drive_db,
                ef_max
            );
            let t = tail(&out, FS, 0.3);
            let hi = goertzel(&t, 12_000.0, FS);
            let got = to_db(hi / hi_off);
            // Доля, которая реально проходит через разделитель на 12 кГц при f_x = 6 кГц, чуть меньше
            // единицы, поэтому держим допуск 1 дБ, а не десятые.
            assert!(
                (got - ef_max).abs() < 1.0,
                "ВЧ прибавила {got:+.2} дБ при возбуждении {ef_max:+.1} дБ"
            );
            let mid = goertzel(&t, 2000.0, FS);
            let mid_shift = to_db(mid / mid_off);
            // Разделитель 24 дБ/окт подмешивает 2 кГц в ветку (~ -19 дБ), и при возбуждении эта
            // примесь тоже получает своё усиление — в противофазе, поэтому середина проседает.
            // Замер: -2,55 дБ на 2 кГц при Vfd +12 дБ (и -1,3 дБ при +6 дБ). Это наклон, а не
            // отдельный фильтр; на реальном материале контур обычно держит +2..+4 дБ. Открытая точка
            // с FIR-разделителем (линейная фаза) — в HANDOFF.md.
            assert!(mid_shift.abs() < 3.0, "середина поехала на {mid_shift:+.2} дБ");
        }
    }

    /// Контур держит уставку: замкнутый контур поднимает наклон к `vref`. Регулятор пропорциональный
    /// (Ka без интегрирующего звена), поэтому остаётся статизм — требуем, чтобы контур выбрал не менее
    /// 60% рассогласования; по расчёту (Ka=3, Kf=0,15, усиление растения ~1) выходит ~68%.
    #[test]
    fn closed_loop_pulls_the_tilt_toward_the_target() {
        let n = (FS * 2.0) as usize;
        let mut input = tone(2000.0, 0.15, n, FS);
        add_tone(&mut input, 12_000.0, 0.02, FS);
        let base_cfg = ExciterConfig {
            amount: 1.0,
            ef_max_db: 12.0,
            oversample: 4,
            guard_on: false,
            headroom_link: false,
            ..ExciterConfig::default()
        };
        let off = ExciterConfig { target_db: -60.0, ef_min_db: 0.0, ef_max_db: 0.0, ..base_cfg };
        let (_o_off, st_off) = run(&off, &input);
        let tilt0 = st_off.tilt_db;

        let target = -6.0;
        let cfg = ExciterConfig { target_db: target, ..base_cfg };
        let (_out, st) = run(&cfg, &input);
        let want = target - tilt0;
        let moved = st.tilt_db - tilt0;
        assert!(want > 6.0, "рассогласования на старте слишком мало: {want:.2} дБ");
        assert!(
            moved >= 0.6 * want,
            "контур выбрал только {:.0}% рассогласования ({moved:+.2} из {want:+.2} дБ), Vfd = {:+.2} дБ",
            moved / want * 100.0,
            st.drive_db
        );
        assert!(st.drive_db > 3.0, "контур не поднял возбуждение: {:+.2} дБ", st.drive_db);
        assert!(st.drive_db <= 12.0 + 0.01, "Vfd выше потолка: {:+.2} дБ", st.drive_db);
    }

    /// Насколько бы контур ни возбудил, насыщённая ветка точечно не выходит за ±1 — потолок для пика
    /// создают `Efmax` и переменный потолок, а не деление на `g`.
    #[test]
    fn saturated_branch_stays_pointwise_bounded() {
        let n = (FS * 1.0) as usize;
        let mut input = tone(2000.0, 0.5, n, FS);
        add_tone(&mut input, 12_000.0, 0.5, FS);
        let cfg = ExciterConfig {
            target_db: 60.0,
            amount: 1.0,
            ef_max_db: 30.0,
            oversample: 4,
            guard_on: false,
            headroom_link: false,
            ..ExciterConfig::default()
        };
        let (out, st) = run(&cfg, &input);
        assert!(st.drive_db > 25.0, "контур не вышел на большой потолок: {:+.2} дБ", st.drive_db);
        let t = tail(&out, FS, 0.3);
        let peak = t.iter().fold(0.0f64, |a, v| a.max(v.abs()));
        // |x - h| <= ~0.51 (низ + зазор разделителя), |h_sat| <= 1, плюс звон антиалиасного фильтра.
        assert!(peak < 1.8, "пик выхода {peak:.3} — насыщённая ветка не ограничена");
    }

    #[test]
    fn sibilance_guard_pulls_the_drive_down() {
        // 7 кГц внутри полосы стража (5-9 кГц) против тихой середины: по измерителю сибилянты
        // вылезли на +7,5 дБ над серединой, и при guard_db = 0 страж снимает ровно столько же.
        let n = (FS * 1.5) as usize;
        let mut input = tone(2000.0, 0.05, n, FS);
        add_tone(&mut input, 7000.0, 0.3, FS);
        let mut off = cfg_with(20.0);
        off.guard_on = false;
        let mut on = cfg_with(20.0);
        on.guard_on = true;
        on.guard_db = 0.0;
        let (out_off, st_off) = run(&off, &input);
        let (out_on, st_on) = run(&on, &input);
        assert!(
            st_off.drive_db - st_on.drive_db > 3.0,
            "страж не сработал: без него {:+.2} дБ, с ним {:+.2} дБ",
            st_off.drive_db,
            st_on.drive_db
        );
        assert!(st_on.guard_db < -1.0, "страж не показал сигнал стабилизации: {}", st_on.guard_db);
        let t_off = tail(&out_off, FS, 0.5);
        let t_on = tail(&out_on, FS, 0.5);
        let cut = to_db(goertzel(&t_off, 7000.0, FS) / goertzel(&t_on, 7000.0, FS).max(1e-12));
        assert!(
            cut > 2.0,
            "страж не убрал подъём в полосе сибилянтов: {cut:+.2} дБ (Vfd без него {:+.2} дБ)",
            st_off.drive_db
        );

        // Тот же случай на заводском пороге. Замер по 12 трекам (27.11.2026) показал, что полоса
        // сибилянтов выше середины всего на 1,1% блоков, поэтому порог стоит держать низким —
        // и он обязан ловить случай вроде этого (сибилянты вылезли на +7,5 дБ), иначе заводская
        // настройка — просто выключатель, висящий на пустоте.
        let factory_guard = ExciterConfig::default().guard_db;
        let mut factory = cfg_with(20.0);
        factory.guard_on = true;
        let (_, st_f) = run(&factory, &input);
        assert!(
            st_off.drive_db - st_f.drive_db > 1.5,
            "заводской порог {factory_guard:+.1} дБ не поймал сибилянты: без стража {:+.2} дБ, с ним {:+.2} дБ",
            st_off.drive_db,
            st_f.drive_db
        );
        assert!(
            st_f.sib_mid_db > factory_guard,
            "измерение стража не показывает подъём сибилянтов: {:+.2} дБ при пороге {:+.1} дБ",
            st_f.sib_mid_db,
            factory_guard
        );
    }

    #[test]
    fn variable_ceiling_reduces_drive_when_the_output_is_over() {
        let n = (FS * 1.5) as usize;
        let mut input = tone(2000.0, 1.2, n, FS); // заведомо горячий вход
        add_tone(&mut input, 10_000.0, 0.05, FS);
        let mut off = cfg_with(20.0);
        off.headroom_link = false;
        let mut on = cfg_with(20.0);
        on.headroom_link = true;
        let (_o1, st_off) = run(&off, &input);
        let (_o2, st_on) = run(&on, &input);
        assert!(
            st_off.drive_db - st_on.drive_db > 3.0,
            "переменный потолок не сработал: без него {} дБ, с ним {} дБ",
            st_off.drive_db,
            st_on.drive_db
        );
        assert!(st_on.headroom_db < 0.0, "запас должен быть отрицательным: {}", st_on.headroom_db);
    }

    /// Ручка обязана доезжать до нового положения, а не перепрыгивать его.
    ///
    /// Ступенька `Output` на −40 дБ посередине прогона: без следящего звена весь сигнал срезался бы на
    /// границе блока, и это щелчок на весь микс. Со звеном (`KNOB_FOLLOW_MS`) спад растянут, и через
    /// 10 мс после ступеньки выход ещё далеко от новой уставки, а к 100 мс — уже почти на месте.
    #[test]
    fn knob_steps_are_followed_and_not_stepped() {
        let mut cfg = cfg_with(-60.0);
        cfg.ef_min_db = 0.0;
        cfg.ef_max_db = 0.0;
        cfg.headroom_link = false;
        cfg.amount = 1.0;
        let mut stepped = cfg;
        stepped.out_db = -40.0;

        let n = (FS * 0.6) as usize;
        let step_at = (FS * 0.2) as usize;
        let input = tone(2000.0, 0.5, n, FS);

        let mut d = Exciter::new(FS, &cfg);
        let mut st = ExciterStats::default();
        let mut l: Vec<f32> = input.iter().map(|v| *v as f64 as f32).collect();
        let mut r = l.clone();
        let mut i = 0;
        while i < n {
            let m = (n - i).min(MAX_CHUNK);
            let c = if i >= step_at { &stepped } else { &cfg };
            d.process(&mut l[i..i + m], &mut r[i..i + m], c, &mut st);
            i += m;
        }
        let out: Vec<f64> = l.iter().map(|v| *v as f64).collect();

        // Окна по 10 мс (20 полных периодов 2 кГц — Goertzel берёт их без ск leakage). Отсчёт от
        // момента, когда ступенька уже прошла тракт целиком: латентность плагина.
        let dly = d.latency_samples();
        let win = 480usize;
        let amp_at = |ms_after_step: usize| {
            let start = step_at + dly + (ms_after_step * FS as usize) / 1000;
            goertzel(&out[start..start + win], 2000.0, FS)
        };
        let early = amp_at(10);
        let late = amp_at(100);

        // Через 10 мс (это один `KNOB_FOLLOW_MS`) пройдено около 63% пути в линейной амплитуде:
        // 0,5 · 0,37 ≈ 0,19. Без звена было бы 0,005 — порог 0,05 разделяет эти случаи в 10 раз.
        assert!(early > 0.05, "ступенька в Output отыгралась скачком: через 10 мс амплитуда {early}");
        assert!(late < 0.008, "следящее звено не доехало до уставки: через 100 мс амплитуда {late}");
        // Спад монотонный: промежуточные окна строго меньше предыдущего — иначе это не спад, а
        // ступеньки на границах блоков.
        let (mut prev, mut worst_step_up) = (early, 0.0f64);
        for ms in [20, 30, 40, 60, 80] {
            let a = amp_at(ms);
            worst_step_up = worst_step_up.max(a - prev);
            prev = a;
        }
        assert!(worst_step_up <= 1e-9, "уровень местами подпрыгивает при спадe: {worst_step_up}");
    }

    /// Старп и сброс — не движение ручки: следящее звено обязано стартовать сразу с позиции ручек,
    /// иначе каждое включение плагина звучало бы как плавно наезжающий эффект.
    #[test]
    fn a_reset_starts_at_the_knob_position_not_from_zero() {
        let mut cfg = cfg_with(-60.0);
        cfg.ef_min_db = 0.0;
        cfg.ef_max_db = 0.0;
        cfg.headroom_link = false;
        cfg.out_db = -6.0;
        let n = (FS * 0.2) as usize;
        let input = tone(2000.0, 0.5, n, FS);
        let (out, _) = run(&cfg, &input);

        let dly = 96 + firsplit::DELAY;
        let win = 480usize;
        let early = goertzel(&out[dly + 240..dly + 240 + win], 2000.0, FS);
        let late = goertzel(&out[n - win..], 2000.0, FS);
        let want = 0.5 * from_db(cfg.out_db);
        assert!(
            (early - want).abs() < 0.01,
            "первые 10 мс после задержки: {early}, а ручка сразу просила {want}"
        );
        assert!((early - late).abs() < 0.005, "уровень наехал за прогон: {early} -> {late}");
    }

    /// `Amount` в ноль — это спад, а не обрыв: возбуждённая ветка обязана доиграть сглаживание,
    /// иначе на «Amount -> 0» слышен щелчок.
    #[test]
    fn turning_amount_down_fades_instead_of_cutting() {
        // Возбуждение заперто на +12 дБ, поэтому контур на движение ручки не реагирует вообще:
        // остаётся чистый кроссфейд между сухим сигналом и возбуждённой веткой.
        let mut cfg = cfg_with(20.0);
        cfg.ef_min_db = 12.0;
        cfg.ef_max_db = 12.0;
        cfg.headroom_link = false;
        cfg.amount = 1.0;
        let mut off = cfg;
        off.amount = 0.0;

        let n = (FS * 0.6) as usize;
        let win = 120usize; // 2,5 мс = ровно 25 периодов 10 кГц
        let tone_f = 10_000.0;

        // Два эталона: сколько 10 кГц на выходе при полностью включённой и полностью выключенной
        // ветке. Между ними и обязан плавно переезжать спад.
        let input = {
            let mut v = tone(2000.0, 0.15, n, FS);
            add_tone(&mut v, tone_f, 0.3, FS);
            v
        };
        let (out_on, _) = run(&cfg, &input);
        let (out_off, _) = run(&off, &input);
        let boosted = goertzel(&tail(&out_on, FS, 0.05), tone_f, FS);
        let dry = goertzel(&tail(&out_off, FS, 0.05), tone_f, FS);
        assert!(boosted > dry * 1.3, "эталон не годится: с веткой {boosted}, без {dry}");

        // Тот же прогон, но Amount убран посередине.
        let step_at = (FS * 0.2) as usize;
        let mut d = Exciter::new(FS, &cfg);
        let mut st = ExciterStats::default();
        let mut l: Vec<f32> = input.iter().map(|v| *v as f64 as f32).collect();
        let mut r = l.clone();
        let mut i = 0;
        while i < n {
            let m = (n - i).min(MAX_CHUNK);
            let c = if i >= step_at { &off } else { &cfg };
            d.process(&mut l[i..i + m], &mut r[i..i + m], c, &mut st);
            i += m;
        }
        let out: Vec<f64> = l.iter().map(|v| *v as f64).collect();
        let dly = d.latency_samples();
        let amp_at = |ms_after_step: usize| {
            let start = step_at + dly + (ms_after_step * FS as usize) / 1000;
            goertzel(&out[start..start + win], tone_f, FS)
        };

        // Первые 2,5 мс после «Amount = 0»: пройдено меньше половины пути. Обрезок дал бы сразу
        // почти `dry`.
        let early = amp_at(0);
        assert!(
            early > dry + 0.7 * (boosted - dry),
            "Amount в ноль отыгрался обрезком: с веткой {boosted}, сухая {dry}, а через 2,5 мс {early}"
        );
        // К 150 мс ветки не осталось: выход совпал с сухой.
        let late = amp_at(150);
        assert!(
            late < dry + 0.05 * (boosted - dry),
            "ветка не отыграла до нуля: {late} при сухой {dry}"
        );
        // И переезд monotонный: каждое следующее окно тише предыдущего.
        let (mut prev, mut jump) = (early, 0.0f64);
        for ms in [10, 20, 40, 60, 90] {
            let a = amp_at(ms);
            jump = jump.max(a - prev);
            prev = a;
        }
        assert!(jump <= 1e-9, "при спаде Amount уровень местами подпрыгивает: {jump}");
    }

    #[test]
    fn degenerate_settings_stay_finite() {
        let n = (FS * 0.2) as usize;
        let input = tone(3000.0, 0.4, n, FS);
        for split in [0.0, 20.0, 1e9, f64::NAN] {
            for target in [-120.0, 60.0] {
                for os in [0usize, 3, 4, 999] {
                    let cfg = ExciterConfig {
                        split_hz: split,
                        target_db: target,
                        amount: 1.0,
                        loop_gain: 100.0,
                        meas_ms: 0.0,
                        reg_ms: 1e6,
                        lead_ms: 500.0,
                        lag_ms: 0.0,
                        field_ms: 0.0,
                        damp_gain: 1.0,
                        damp_ms: 0.0,
                        ef_min_db: -60.0,
                        ef_max_db: 60.0,
                        oversample: os,
                        ..ExciterConfig::default()
                    };
                    let (out, st) = run(&cfg, &input);
                    assert!(st.drive_db.is_finite(), "Vfd = {} (split {split}, os {os})", st.drive_db);
                    for v in out {
                        assert!(v.is_finite(), "нечисловый выход при split {split}, target {target}, os {os}");
                    }
                }
            }
        }
    }

    #[test]
    fn latency_matches_the_oversampler() {
        // Полная латентность = задержка разделителя + задержка каскада oversampling. КИХ-пара
        // добавляет свои 64 отсчёта на любой частоте раздела (окно всегда по центру массива).
        for (os, want) in [(1usize, 0usize), (2, 64), (4, 96), (8, 112)] {
            let cfg = ExciterConfig { oversample: os, split: SplitKind::Iir { sections: 1 }, ..ExciterConfig::default() };
            let d = Exciter::new(FS, &cfg);
            assert_eq!(d.latency_samples(), want, "фактор {os}, БИХ-разделитель");
            let cfg = ExciterConfig { oversample: os, ..ExciterConfig::default() };
            let d = Exciter::new(FS, &cfg);
            assert_eq!(d.latency_samples(), want + firsplit::DELAY, "фактор {os}, КИХ-разделитель");
        }
        for fx in [500.0, 6000.0, 20_000.0] {
            let cfg = ExciterConfig { split_hz: fx, oversample: 4, ..ExciterConfig::default() };
            assert_eq!(Exciter::new(FS, &cfg).latency_samples(), 96 + firsplit::DELAY, "f_x = {fx}");
        }
    }
}
