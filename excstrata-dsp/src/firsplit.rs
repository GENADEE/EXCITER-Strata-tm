//! КИХ-разделитель полосы возбуждения с линейной фазой.
//!
//! Это ответ на открытую точку №1/№2 в `HANDOFF.md`. Поправка эсайтера складывается с сухим сигналом
//! (`y = x + amount·(h_sat - h)`), поэтому у минимально-фазного разделителя фаза ВЧ-ветки в полосе
//! гуляет на 360°, и подъём на части частот превращается в вырез (у Butterworth 48 дБ/окт на `f_x`
//! получается **-6,3 дБ** при возбуждении +12 дБ). Плюс пологий срез пропускает середину в ветку
//! возбуждения (на 2 кГц при `f_x = 6 кГц` — **-19 дБ**), и при возбуждении эта примесь едет следом.
//!
//! Здесь обе полосы — КИХ с линейной фазой, и они **комплементарны по амплитуде**:
//!
//! ```text
//! LP(z) = Σ b[k] z^-k,  b[k] = b[TAPS-1-k]   (нулевой фазы, групповая задержка D = (TAPS-1)/2)
//! HP(z) = z^-D - LP(z)
//! ```
//!
//! Из этого следует всё, что нужно эсайтеру:
//!
//! - амплитуды полос суммируются в единицу: `A_lp(f) + A_hp(f) = 1` на всех частотах;
//! - у обеих полос одна и та же групповая задержка `D` (целое число отсчётов, `TAPS` нечётное),
//!   поэтому сухой сигнал и ветка возбуждения совпадают по фазе и поправка всегда складывается;
//! - подъём = `1 + amount·(g - 1)·A_hp(f) ≥ 1` при `g > 1` — провалов нет по построению;
//! - при `g = 1` (`Vfd = 0`) тракт прозрачен с точностью до чистого запаса задержки в `D` отсчётов.
//!
//! Проект — окно Кайзера (формулы Kaiser 1976, те же, что в `scipy.signal.windows.kaiser` и в
//! классическом методе проектирования): длину и форму окна берём из требуемой ширины переходной
//! полосы и требуемого подавления, а потом кладём проект **по центру** массива фиксированной длины.
//! Вне эффективного окна коэффициенты равны ровно нулю, поэтому латентность не зависит от ручки `f_x`,
//! хотя сам фильтр на высоких `f_x` короткий.
//!
//! Движок держит два набора коэффициентов: проект под текущую ручку (`target`) и тот, что считается
//! прямо сейчас (`b`). Между ними каждый отсчёт идёт однополюсное сглаживание, поэтому автоматизация
//! `f_x` не щёлкает. Сглаживание сохраняет и симметрию (оба набора симметричны, шаг один и тот же),
//! значит комплементарность и линейная фаза держатся на каждом отсчёте, а не только в установившемся
//! режиме.

use std::f64::consts::PI;

/// Длина разделителя в отсчётах. Нечётная — тогда групповая задержка `D` целая, и комплементарная
/// ветка `z^-D - LP` тоже линейно-фазная с той же задержкой.
///
/// 129 отсчётов = 64 отсчёта латентности (1,33 мс при 48 кГц). Это верхняя граница проекта: при
/// `TRANSITION_RATIO = 0,5` длины хватает на 100 дБ подавления вплоть до `f_x ≈ 4,5 кГц`, а ниже
/// подавление честно падает (см. [`Design::stopband_db`]) — там полоса возбуждения и так перекрывает
/// середину 1–4 кГц, так что это не та цена, за которую стоит платить латентностью.
pub const TAPS: usize = 129;

/// Групповая задержка разделителя в отсчётах; она же сдвиг центра окна в массиве коэффициентов.
pub const DELAY: usize = (TAPS - 1) / 2;

/// Ширина переходной полосы как доля частоты раздела: полосы делятся от `0,75·f_x` до `1,25·f_x`.
/// Доля, а не герцы, потому что смысл у ручки именно `f_x`: при фиксированных герцах раздел на
/// 12 кГц стал бы абсурдно пологим, а на 500 Гц — невозможным для этой длины.
pub const TRANSITION_RATIO: f64 = 0.5;

/// Требуемое подавление в стополосе, дБ. Если длины окна на это не хватает (низкие `f_x`), проект
/// строится по той длине, что есть, и фактическое подавление считается честно — см.
/// [`Design::stopband_db`].
pub const STOPBAND_DB: f64 = 100.0;

/// Постоянная сглаживания коэффициентов при движении ручки `f_x`, мс. За `3τ` проект почти полностью
/// сменяется, щелчка нет.
///
/// 12.12.2026: поднята с 3 мс до 10 мс вместе с ответом на «сделай регулировку плавнее». Слышимый
/// переход — за `3τ` = 30 мс, а полностью проект догоняет уставку примерно за `21τ` ≈ 200 мс: окно
/// 129 отсчётов, и последний отвод обязан дойти до цели с точностью 1e-9, иначе тракт считается ещё
/// перестраивающимся. Медленнее 10 мс делать не стоит: на быстром взмахе ручки разделитель начал бы
/// отставать от слуха, а на автоматизации полосы это превратилось бы в размазанный на полсекунды
/// кроссовер.
pub const RETUNE_MS: f64 = 10.0;

/// Нижняя граница частоты раздела: ниже неё делить слышимый спектр уже нечего.
pub const MIN_SPLIT_HZ: f64 = 20.0;

/// Коэффициент формулы Кайзера `M ≈ (A - 7,95) / (14,36·ΔF)`, где `ΔF = Δf/fs` — ширина переходной
/// полосы в долях частоты дискретизации (циклах на отсчёт). Проверка на себя: при `A = 80 дБ`
/// получается `M·ΔF ≈ 5`, та самая эмпирика Кайзера, что и в учебниках.
const KAISER_K: f64 = 14.36;

/// Модифицированная функция Бесселя `I0` рядом: тот же ряд, что в эталонной реализации окна Кайзера.
fn bessel_i0(x: f64) -> f64 {
    let t = x * x * 0.25;
    let mut sum = 1.0;
    let mut term = 1.0;
    for k in 1..64 {
        let kf = k as f64;
        term *= t / (kf * kf);
        sum += term;
        if term < sum * 1e-18 {
            break;
        }
    }
    sum
}

/// Форма окна Кайзера по требуемому подавлению (стандартные кусочные формулы Кайзера).
fn kaiser_beta(a_db: f64) -> f64 {
    if a_db > 50.0 {
        0.1102 * (a_db - 8.7)
    } else if a_db >= 21.0 {
        0.5842 * (a_db - 21.0).powf(0.4) + 0.07886 * (a_db - 21.0)
    } else {
        0.0
    }
}

/// Шаг однополюсного сглаживания коэффициентов на один отсчёт для постоянной [`RETUNE_MS`].
fn step_alpha(fs: f64) -> f64 {
    1.0 - (-1.0 / (fs * RETUNE_MS * 1e-3)).exp()
}

/// Приводит частоту раздела к осмысленному диапазону. `NaN` и бесконечность — это не «очень низко»
/// и не «очень высоко», а отсутствие числа, поэтому они уходят в заводскую частоту.
pub fn clamp_split_hz(fc_hz: f64, fs: f64) -> f64 {
    let fs = if fs.is_finite() && fs > 0.0 { fs } else { 48_000.0 };
    if fc_hz.is_finite() {
        fc_hz.clamp(MIN_SPLIT_HZ, fs * 0.49)
    } else {
        (6000.0f64).min(fs * 0.49).max(MIN_SPLIT_HZ)
    }
}

/// Спроектированный разделитель: коэффициенты ФНЧ, уложенные по центру массива фиксированной длины.
///
/// `m` — эффективная длина проекта (нечётная). Вне `[DELAY-(m-1)/2 .. DELAY+(m-1)/2]` коэффициенты
/// равны ровно нулю, поэтому тракт всегда идёт с задержкой [`DELAY`], сколько бы taps ни требовалось
/// на данной частоте.
#[derive(Clone, Copy, Debug)]
pub struct Design {
    /// Коэффициенты ФНЧ; симметричны относительно `DELAY`.
    pub b: [f64; TAPS],
    /// Частота раздела, под которую спроектирован фильтр (уже приведённая к диапазону).
    pub fc_hz: f64,
    /// Эффективная длина окна (нечётная, `<= TAPS`).
    pub m: usize,
    /// Ширина переходной полосы, Гц.
    pub transition_hz: f64,
    /// Достигнутое подавление в стополосе, дБ. При низких `f_x` длины окна не хватает, и цифра
    /// честно меньше [`STOPBAND_DB`].
    pub stopband_db: f64,
}

impl Design {
    /// Проект КИХ-ФНЧ под частоту раздела `fc_hz` на частоте дискретизации `fs`.
    pub fn new(fc_hz: f64, fs: f64) -> Self {
        let fs = if fs.is_finite() && fs > 0.0 { fs } else { 48_000.0 };
        let fc_hz = clamp_split_hz(fc_hz, fs);
        let transition = (TRANSITION_RATIO * fc_hz).max(1.0);

        // Длина по формуле Кайзера, округлённая вверх до нечётной, и фактическое подавление: если
        // окно короче требуемого, подавление считается по той длине, что реально есть.
        let need = (STOPBAND_DB - 7.95) * fs / (KAISER_K * transition);
        let mut m = need.ceil() as usize;
        if m % 2 == 0 {
            m += 1;
        }
        m = m.clamp(5, TAPS);
        if m % 2 == 0 {
            m -= 1;
        }
        let stopband = STOPBAND_DB.min(7.95 + KAISER_K * (m - 1) as f64 * transition / fs);
        let beta = kaiser_beta(stopband);

        let fc = fc_hz / fs;
        let half = (m - 1) / 2;
        let start = DELAY - half;
        let mut b = [0.0f64; TAPS];
        let i0b = bessel_i0(beta);
        for j in 0..m {
            let x = j as f64 - half as f64;
            let ideal = if x == 0.0 {
                2.0 * fc
            } else {
                (2.0 * PI * fc * x).sin() / (PI * x)
            };
            let u = (j as f64 - (m - 1) as f64 * 0.5) / ((m - 1) as f64 * 0.5);
            let arg = (1.0 - u * u).max(0.0).sqrt();
            let w = bessel_i0(beta * arg) / i0b;
            b[start + j] = ideal * w;
        }

        // ФНЧ обязан отдавать постоянную ровно как есть: иначе в комплементарную ветку
        // (`z^-D - LP`) утекает постоянная составляющая, а её эсайтер усилит и насытит. Для штатных
        // `f_x` поправка порядка 1e-5, для низких — заметная.
        let dc: f64 = b.iter().sum();
        if dc.abs() > 1e-9 {
            for v in b.iter_mut() {
                *v /= dc;
            }
        }

        Self { b, fc_hz, m, transition_hz: transition, stopband_db: stopband }
    }

    /// Нулевая фаза на частоте `f`: `A(ω) = b[D] + 2·Σ b[k]·cos(ω·(D-k))`. Модуль комплементарной
    /// ВЧ-ветки — это `1 - A(ω)`.
    pub fn amp(&self, f: f64, fs: f64) -> f64 {
        let w = 2.0 * PI * f / fs;
        let mut a = self.b[DELAY];
        for k in 0..DELAY {
            let c = self.b[k];
            if c != 0.0 {
                a += 2.0 * c * (w * (DELAY - k) as f64).cos();
            }
        }
        a
    }

    /// Отклик ВЧ-ветки (то, что возбуждается), дБ.
    pub fn hp_db(&self, f: f64, fs: f64) -> f64 {
        crate::to_db((1.0 - self.amp(f, fs)).abs() as f64)
    }
}

/// Разделитель в работе: целевой проект плюс набор коэффициентов, который считается прямо сейчас.
///
/// Один [`Splitter`] на пару каналов — как один возбудитель на машину: коэффициенты общие,
/// линии задержки свои.
#[derive(Clone, Debug)]
pub struct Splitter {
    target: Design,
    /// Коэффициенты, которые реально складываются в траке.
    b: [f64; TAPS],
    /// Активное окно: пока идёт сглаживание — максимум старого и нового проекта.
    m: usize,
    alpha: f64,
    dirty: bool,
    want_fc_hz: f64,
    fs: f64,
}

impl Splitter {
    pub fn new(fc_hz: f64, fs: f64) -> Self {
        let fs = if fs.is_finite() && fs > 0.0 { fs } else { 48_000.0 };
        let target = Design::new(fc_hz, fs);
        Self {
            b: target.b,
            m: target.m,
            alpha: step_alpha(fs),
            dirty: false,
            want_fc_hz: target.fc_hz,
            fs,
            target,
        }
    }

    /// Ставит цель по ручке `f_x`. Считает проект только если ручка действительно сдвинулась;
    /// в установившемся режиме это один `if` на блок.
    pub fn set_split(&mut self, fc_hz: f64, fs: f64) {
        let fs = if fs.is_finite() && fs > 0.0 { fs } else { 48_000.0 };
        let fc = clamp_split_hz(fc_hz, fs);
        if fc == self.want_fc_hz && fs == self.fs {
            return;
        }
        let fs_changed = fs != self.fs;
        self.want_fc_hz = fc;
        self.fs = fs;
        self.alpha = step_alpha(fs);
        self.target = Design::new(fc, fs);
        if fs_changed {
            // При смене частоты дискретизации перестраивается весь тракт, кроссфейд не нужен.
            self.snap();
        } else {
            // Пока коэффициенты догоняют цель, активны оба проекта: окно — объединение.
            self.m = self.m.max(self.target.m);
            self.dirty = true;
        }
    }

    /// Один шаг сглаживания. Вызывать раз на отсчёт (коэффициенты общие для обоих каналов).
    #[inline]
    pub fn advance(&mut self) {
        if !self.dirty {
            return;
        }
        let half = (self.m - 1) / 2;
        let start = DELAY - half;
        let mut worst = 0.0f64;
        for t in start..start + self.m {
            let d = self.target.b[t] - self.b[t];
            if d != 0.0 {
                self.b[t] += self.alpha * d;
                let a = d.abs();
                if a > worst {
                    worst = a;
                }
            }
        }
        if worst <= 1e-9 {
            self.b = self.target.b;
            self.m = self.target.m;
            self.dirty = false;
        }
    }

    /// Сброс: коэффициенты сразу становятся целевыми, без переходного процесса.
    pub fn snap(&mut self) {
        self.b = self.target.b;
        self.m = self.target.m;
        self.dirty = false;
    }

    #[inline]
    pub fn coeffs(&self) -> &[f64; TAPS] {
        &self.b
    }

    #[inline]
    pub fn window(&self) -> usize {
        self.m
    }

    pub fn design(&self) -> Design {
        self.target
    }

    /// Идёт ли сейчас сглаживание (ручка `f_x` недавно уехала).
    pub fn settling(&self) -> bool {
        self.dirty
    }
}

/// Линия задержки КИХ-разделителя, одна на канал. Буфер фиксированный: аллокаций в траке нет.
#[derive(Clone, Debug)]
pub struct Fir {
    buf: [f64; TAPS],
    w: usize,
}

impl Default for Fir {
    fn default() -> Self {
        Self::new()
    }
}

impl Fir {
    pub fn new() -> Self {
        Self { buf: [0.0; TAPS], w: 0 }
    }

    /// Прогоняет отсчёт через ФНЧ и сразу отдаёт комплементарную ВЧ-ветку `x[n-D] - lp`.
    ///
    /// Симметричные отводы складываются попарно, поэтому умножений ровно `(m+1)/2` вместо `m`.
    #[inline]
    pub fn run(&mut self, x: f64, b: &[f64; TAPS], m: usize) -> (f64, f64) {
        let p = self.w;
        self.buf[p] = x;
        self.w = if p + 1 >= TAPS { 0 } else { p + 1 };

        let half = (m - 1) / 2;
        let start = DELAY - half;
        let end = DELAY + half;

        // x[n-d] лежит в buf[(p - d) mod TAPS]; p — индекс только что записанного отсчёта.
        let mut i1 = p + TAPS - start;
        if i1 >= TAPS {
            i1 -= TAPS;
        }
        let mut i2 = p + TAPS - end;
        if i2 >= TAPS {
            i2 -= TAPS;
        }

        let mut acc = 0.0f64;
        for j in 0..half {
            acc += b[start + j] * (self.buf[i1] + self.buf[i2]);
            i1 += TAPS - 1;
            if i1 >= TAPS {
                i1 -= TAPS;
            }
            i2 += 1;
            if i2 >= TAPS {
                i2 -= TAPS;
            }
        }
        let ic = {
            let v = p + TAPS - DELAY;
            if v >= TAPS {
                v - TAPS
            } else {
                v
            }
        };
        let delayed = self.buf[ic];
        acc += b[DELAY] * delayed;
        (acc, delayed - acc)
    }

    pub fn reset(&mut self) {
        self.buf.fill(0.0);
        self.w = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FS: f64 = 48_000.0;

    /// Прогоняет дельта-функцию через ФНЧ и возвращает его импульсную характеристику.
    fn impulse_lp(d: &Design) -> Vec<f64> {
        let mut f = Fir::new();
        let mut out = Vec::with_capacity(4 * TAPS);
        for i in 0..4 * TAPS {
            let (lp, _) = f.run(if i == 0 { 1.0 } else { 0.0 }, &d.b, d.m);
            out.push(lp);
        }
        out
    }

    #[test]
    fn taps_are_symmetric_and_zero_outside_the_window() {
        for fc in [500.0, 2000.0, 6000.0, 12_000.0, 20_000.0] {
            let d = Design::new(fc, FS);
            for k in 0..DELAY {
                assert_eq!(d.b[k], d.b[TAPS - 1 - k], "несимметричные отводы на {fc} Гц");
            }
            let half = (d.m - 1) / 2;
            for k in 0..DELAY - half {
                assert_eq!(d.b[k], 0.0, "нулевая зона короче окна на {fc} Гц");
                assert_eq!(d.b[TAPS - 1 - k], 0.0, "нулевая зона короче окна на {fc} Гц");
            }
            assert!(d.m % 2 == 1 && d.m >= 5 && d.m <= TAPS, "окно {m} на {fc} Гц", m = d.m);
        }
    }

    #[test]
    fn lowpass_is_linear_phase_with_the_fixed_group_delay() {
        // Линейная фаза с задержкой D = импульсная характеристика симметрична относительно D.
        let d = Design::new(6000.0, FS);
        let h = impulse_lp(&d);
        let mut worst = 0.0f64;
        for n in 0..=DELAY {
            worst = worst.max((h[DELAY - n] - h[DELAY + n]).abs());
        }
        assert!(worst < 1e-12, "импульсная характеристика не симметрична вокруг {DELAY}: {worst}");
    }

    #[test]
    fn branches_sum_to_a_pure_delay() {
        // Сумма полос обязана давать ровно дельта-функцию, сдвинутую на D: это проверка и
        // комплементарности, и того, что кольцевой буфер в [`Fir::run`] берёт правильные отсчёты.
        for fc in [500.0, 6000.0, 20_000.0] {
            let d = Design::new(fc, FS);
            let mut f = Fir::new();
            let mut worst = 0.0f64;
            for i in 0..(4 * TAPS) {
                let (lp, hp) = f.run(if i == 0 { 1.0 } else { 0.0 }, &d.b, d.m);
                let want = if i == DELAY { 1.0 } else { 0.0 };
                worst = worst.max((lp + hp - want).abs());
            }
            assert!(worst < 1e-15, "f_x = {fc} Гц: lp + hp не сошлось с чистым запасом задержки ({worst})");
        }
    }

    #[test]
    fn split_is_half_amplitude_at_the_split_frequency() {
        for fc in [2000.0, 6000.0, 12_000.0, 20_000.0] {
            let d = Design::new(fc, FS);
            let a = d.amp(fc, FS);
            assert!((a - 0.5).abs() < 0.01, "на f_x = {fc} Гц ФНЧ отдаёт {a}, ожидалось 0,5");
        }
        // Нижний край ручки (1 кГц): подавление всего ~27 дБ, и нормировка на постоянную (она нужнее,
        // чтобы в ветку возбуждения не утекала постоянная составляющая) сдвигает точку 0,5. Это честная
        // цена короткого фильтра, и она помнится тестом, а не правится под неё.
        let bottom = Design::new(1000.0, FS);
        let a = bottom.amp(1000.0, FS);
        assert!((a - 0.5).abs() < 0.02, "на 1 кГц точка 0,5 уехала слишком далеко: {a}");
        // Ядро принимает и то, что ручкой ниже не пускает; там сдвиг заметнее (см. print-тест).
        let below = Design::new(500.0, FS);
        let b = below.amp(500.0, FS);
        assert!((b - 0.5).abs() < 0.06, "на 500 Гц точка 0,5 уехала слишком далеко: {b}");
    }

    /// Числа про дно диапазона ручки — для `ALGORITHM.md` и `PARAMS.md`.
    #[test]
    #[ignore]
    fn print_bottom_of_the_knob_range() {
        for fc in [500.0, 1000.0, 2000.0, 6000.0] {
            let d = Design::new(fc, FS);
            println!(
                "f_x = {fc:>6.0} Гц: окно {}/{} отводов, переход ±{:.0} Гц, подавление {:+.1} дБ, \
                 ФНЧ на f_x = {:.4} (сдвиг точки 0,5: {:+.1}%), ВЧ-ветка на f_x = {:.4}",
                d.m,
                TAPS,
                d.transition_hz,
                d.stopband_db,
                d.amp(fc, FS),
                (d.amp(fc, FS) - 0.5) * 200.0,
                1.0 - d.amp(fc, FS)
            );
        }
    }

    #[test]
    fn transition_and_stopband_match_the_design() {
        let d = Design::new(6000.0, FS);
        let t = d.transition_hz;
        assert!((t - 3000.0).abs() < 1.0, "переходная полоса {t} Гц при f_x = 6 кГц");
        // ФНЧ держит всё ниже переходной полосы и отпускает всё выше неё; ВЧ-ветка — наоборот.
        // Раз полосы комплементарны, «ФНЧ закрылся на 9 кГц» — это одновременно «ВЧ-ветка прошла
        // 9 кГц без потерь».
        let lp_above = d.amp(6000.0 + t, FS);
        let hp_below = 1.0 - d.amp(6000.0 - t, FS);
        assert!(lp_above < 1e-4, "ФНЧ не закрылся на 9 кГц: {:+.1} дБ", 20.0 * lp_above.max(1e-12).log10());
        assert!(hp_below < 1e-4, "ВЧ-ветка не закрылась на 3 кГц: {:+.1} дБ", 20.0 * hp_below.max(1e-12).log10());
        // Прохождение: ФНЧ на 3 кГц — почти без потерь.
        assert!((d.amp(3000.0, FS) - 1.0).abs() < 1e-4, "ФНЧ на 3 кГц: {:+.1} дБ", 20.0 * d.amp(3000.0, FS).log10());
        assert!(d.stopband_db > 80.0, "подавление {:+.1} дБ, ожидалось больше 80", d.stopband_db);
    }

    #[test]
    fn mid_band_does_not_leak_into_the_excitation_branch() {
        // Открытая точка №2: у БИХ 24 дБ/окт на 2 кГц при f_x = 6 кГц в ветку приходило -19 дБ
        // сигнала, и возбуждение гоняло эту примесь. Здесь на 2 кГц — глубокое подавление.
        let d = Design::new(6000.0, FS);
        let leak = 1.0 - d.amp(2000.0, FS);
        assert!(leak < 1e-4, "на 2 кГц в ветку уходит {:+.1} дБ", 20.0 * leak.max(1e-12).log10());
        let leak4 = 1.0 - d.amp(4000.0, FS);
        assert!(leak4 < 1e-4, "на 4 кГц (верх середины) в ветку уходит {:+.1} дБ", 20.0 * leak4.max(1e-12).log10());
    }

    #[test]
    fn lowpass_passes_dc_and_the_highpass_rejects_it() {
        // Постоянная в ветке возбуждения — это потом насыщение и смещение, поэтому ФНЧ обязан
        // отдать постоянную ровно 1, а комплементарная ветка — ровно 0.
        let mut f = Fir::new();
        let d = Design::new(6000.0, FS);
        let mut lp = 0.0;
        let mut hp = 0.0;
        for _ in 0..(2 * TAPS + 16) {
            let (a, b) = f.run(1.0, &d.b, d.m);
            lp = a;
            hp = b;
        }
        assert!((lp - 1.0).abs() < 1e-9, "ФНЧ на постоянном = {lp}");
        assert!(hp.abs() < 1e-9, "ВЧ-ветка на постоянном = {hp}");
    }

    #[test]
    fn run_matches_the_designed_response() {
        // Отклик самого тракта (а не формулы) на тоне: амплитуда ВЧ-ветки совпадает с проектом.
        // Задержка нас не волнует — Goertzel мерит только амплитуду.
        for fc in [2000.0, 6000.0, 12_000.0] {
            let d = Design::new(fc, FS);
            let t = d.transition_hz;
            for f in [fc - t, fc, fc + t, fc + 4.0 * t] {
                if f <= 20.0 || f >= FS * 0.5 {
                    continue;
                }
                let n = 4096;
                let mut fir = Fir::new();
                let w = 2.0 * PI * f / FS;
                let c = 2.0 * w.cos();
                let (mut s1, mut s2) = (0.0f64, 0.0f64);
                for i in 0..n {
                    let x = (2.0 * PI * f * i as f64 / FS).sin();
                    let (_, hp) = fir.run(x, &d.b, d.m);
                    let s = hp + c * s1 - s2;
                    s2 = s1;
                    s1 = s;
                }
                let amp = (s1 * s1 + s2 * s2 - c * s1 * s2).max(0.0).sqrt() / (n as f64 * 0.5);
                let want = 1.0 - d.amp(f, FS);
                assert!(
                    (amp - want).abs() < 0.02,
                    "f_x {fc} Гц, f {f:.0} Гц: тракт отдал {amp}, проект обещает {want}"
                );
            }
        }
    }

    #[test]
    fn retuning_the_split_fades_instead_of_clicking() {
        // Резко переставляем f_x посередине прогона и смотрим, не появился ли щелчок:
        // приращение выхода не должно заметно превышать обычное приращение установившегося сигнала.
        let mut sp = Splitter::new(6000.0, FS);
        let mut fir = Fir::new();
        let f = 1000.0;
        // Постоянная сглаживания — 10 мс, а «проект догнал» считается по остатку 1e-9 на каждом
        // отводе: это ~21τ, то есть около 200 мс. Прогон обязан быть длиннее, иначе проверка
        // «за проект догнал новую уставку» срывается наполовине перехода.
        let n = 24_576;
        let switch = 2048;
        let mut prev = 0.0;
        let mut steady_step = 0.0f64;
        let mut retune_step = 0.0f64;
        for i in 0..n {
            if i == switch {
                sp.set_split(2000.0, FS);
            }
            sp.advance();
            let x = 0.5 * (2.0 * PI * f * i as f64 / FS).sin();
            let (lp, _) = fir.run(x, sp.coeffs(), sp.window());
            let step = (lp - prev).abs();
            prev = lp;
            if i > switch + 64 && i < n - 64 {
                retune_step = retune_step.max(step);
            } else if i > 256 && i < switch {
                steady_step = steady_step.max(step);
            }
        }
        assert!(
            retune_step <= steady_step * 1.5 + 1e-9,
            "щелчок при смене f_x: {} против {} в установившемся режиме",
            retune_step,
            steady_step
        );
        assert!(!sp.settling(), "за {n} отсчётов проект так и не догнал новую уставку");
    }

    #[test]
    fn retuning_keeps_the_branches_complementary() {
        // На каждом отсчёте сглаживания сумма полос обязана давать чистый запас задержки:
        // hp = x[n-D] - lp выполняется по построению, а вот линейная фаза — нет.
        let mut sp = Splitter::new(6000.0, FS);
        sp.set_split(2500.0, FS);
        let mut fir = Fir::new();
        let mut worst_sym = 0.0f64;
        for i in 0..2000 {
            sp.advance();
            let x = if i == 0 { 1.0 } else { (2.0 * PI * 3000.0 * i as f64 / FS).sin() };
            fir.run(x, sp.coeffs(), sp.window());
        }
        // Симметрия текущих коэффициентов — то, что держит линейную фазу во время сглаживания.
        let b = sp.coeffs();
        for k in 0..TAPS {
            worst_sym = worst_sym.max((b[k] - b[TAPS - 1 - k]).abs());
        }
        assert!(worst_sym < 1e-15, "сглаживание сломало симметрию отводов: {worst_sym}");
    }

    #[test]
    fn latency_does_not_depend_on_the_split_frequency() {
        // Латентность плагина считается из DELAY, поэтому она не имеет права прыгать вместе с ручкой.
        for fc in [20.0, 500.0, 6000.0, 20_000.0, 1e9, f64::NAN] {
            let d = Design::new(fc, FS);
            let half = (d.m - 1) / 2;
            assert_eq!(2 * (DELAY - half), TAPS - d.m, "окно не по центру на {fc}");
            assert_eq!(d.b[..(DELAY - half)].iter().fold(0.0, |a, v| a + v.abs()), 0.0);
        }
        assert_eq!(DELAY, 64);
    }

    /// Печатные числа проекта по всему диапазону ручки: сколько отсчётов реально работает, какая
    /// переходная полоса и какое подавление получилось. Нужны для `ALGORITHM.md`, а не для проверки.
    #[test]
    #[ignore]
    fn print_split_design_across_the_range() {
        println!("f_x, Гц   окно   переход, Гц   подавление, дБ   ВЧ-ветка, дБ: 1к 2к 4к f_x 2·f_x");
        for fc in [500.0, 1000.0, 2000.0, 4000.0, 6000.0, 8000.0, 12_000.0, 16_000.0, 20_000.0] {
            let d = Design::new(fc, FS);
            let hp = |f: f64| d.hp_db(f, FS);
            println!(
                "{:>7.0}  {:>4}   {:>9.0}   {:>10.1}   {:>5.1} {:>5.1} {:>5.1} {:>5.1} {:>5.1}",
                fc,
                d.m,
                d.transition_hz,
                d.stopband_db,
                hp(1000.0),
                hp(2000.0),
                hp(4000.0),
                hp(fc),
                if fc * 2.0 < FS * 0.5 { hp(fc * 2.0) } else { f64::NAN },
            );
        }
    }

    #[test]
    fn degenerate_split_frequencies_stay_finite() {
        for fc in [0.0, -5.0, 1e9, f64::NAN, f64::INFINITY] {
            let d = Design::new(fc, FS);
            for v in d.b.iter() {
                assert!(v.is_finite(), "нечисловой отвод при f_x = {fc}");
            }
            assert!(d.amp(1000.0, FS).is_finite());
            let mut f = Fir::new();
            for i in 0..500 {
                let (lp, hp) = f.run((2.0 * PI * 997.0 * i as f64 / FS).sin(), &d.b, d.m);
                assert!(lp.is_finite() && hp.is_finite(), "нечисловой выход при f_x = {fc}");
            }
        }
        let s = Splitter::new(f64::NAN, FS);
        assert!(s.design().fc_hz.is_finite());
    }

    #[test]
    fn stopband_degrades_honestly_at_the_bottom_of_the_range() {
        // 129 отсчётов на нижнем краю ручки (1 кГц, переход 500 Гц) — это M·ΔF ≈ 1,3 вместо ~6 для
        // 100 дБ: фильтр физически не может быть одновременно коротким, острым и глубоким. Проект обязан
        // это признать, а не рисовать 100 дБ.
        let low = Design::new(1000.0, FS);
        let mid = Design::new(6000.0, FS);
        assert_eq!(low.m, TAPS, "на 1 кГц должно съедаться всё окно");
        assert!(low.stopband_db < mid.stopband_db, "низ диапазона не хуже середины?");
        assert!(
            low.stopband_db > 25.0 && low.stopband_db < 30.0,
            "подавление на 1 кГц: {:+.1} дБ, ожидали честные ~27",
            low.stopband_db
        );
        // Ядро принимает и то, что ручкой ниже не пускает, — и там цифра ещё честнее.
        let below = Design::new(500.0, FS);
        assert!(below.stopband_db < low.stopband_db, "500 Гц лучше, чем 1 кГц?");
        assert!(
            below.stopband_db > 10.0 && below.stopband_db < 25.0,
            "подавление на 500 Гц: {:+.1} дБ, ожидали честные ~18",
            below.stopband_db
        );
        assert!(mid.stopband_db > 95.0, "на 6 кГц подавление {:+.1} дБ", mid.stopband_db);
        // Там, где длины не хватает, окно — всю длину массива, и латентность всё равно одна.
        assert_eq!(mid.m < TAPS, true, "на 6 кГц окно короче массива");
    }
}
