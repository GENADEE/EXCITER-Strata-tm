//! Блоки первого порядка ровно в том виде, в каком они описаны в Excitation System.
//!
//! В описании блока все элементы — передаточные функции вида `K/(1+sT)` и `(1+sTc)/(1+sTB)`. Здесь они
//! дискретизированы билинейно (Tustin), как это делает дискретная модель Simulink, и состоят только из
//! арифметики: ни аллокаций, ни деления в траке.
//!
//! Как и в `biquad`, любое утверждение про фильтр проверяется по самим коэффициентам
//! ([`Lp1::response_db`], [`LeadLag::response_db`]), а не по непрерывной модели: билинейное
//! преобразование расходится с непрерывной передаточной функцией, и проверять надо то, что считается.

use std::f64::consts::PI;

/// `K / (1 + sT)`.
#[derive(Clone, Copy, Debug)]
pub struct Lp1 {
    b0: f64,
    b1: f64,
    a1: f64,
    x1: f64,
    y1: f64,
}

impl Lp1 {
    pub fn new(k: f64, t_ms: f64, fs: f64) -> Self {
        let mut s = Self { b0: k, b1: 0.0, a1: 0.0, x1: 0.0, y1: 0.0 };
        s.set(k, t_ms, fs);
        s
    }

    /// `T <= 0` превращает блок в чистое усиление `k` — это случай `Te = 0` из описания возбудителя.
    /// Отдельная ветка обязательна: билинейная форма при `T = 0` даёт полюс и ноль в `z = -1`, которые
    /// сокращаются только аналитически, а в арифметике оставляют след от предыдущего отсчёта.
    pub fn set(&mut self, k: f64, t_ms: f64, fs: f64) {
        let k = if k.is_finite() { k } else { 0.0 };
        let t = if t_ms.is_finite() { t_ms.max(0.0) } else { 0.0 } * 1e-3;
        if t <= 0.0 {
            self.b0 = k;
            self.b1 = 0.0;
            self.a1 = 0.0;
        } else {
            let c = 2.0 * t * fs;
            self.b0 = k / (1.0 + c);
            self.b1 = self.b0;
            self.a1 = (1.0 - c) / (1.0 + c);
        }
    }

    #[inline]
    pub fn step(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.b1 * self.x1 - self.a1 * self.y1;
        self.x1 = x;
        self.y1 = y;
        y
    }

    #[inline]
    pub fn value(&self) -> f64 {
        self.y1
    }

    /// Начальное состояние (`Vt0`/`Vf0` из описания блока): фильтр сразу стоит на `v`, без переходного
    /// процесса на старте.
    pub fn prime(&mut self, v: f64) {
        self.x1 = v;
        self.y1 = v;
    }

    pub fn reset(&mut self) {
        self.x1 = 0.0;
        self.y1 = 0.0;
    }

    /// Магнитуда на частоте `f` в дБ — по коэффициентам, которые реально считаются.
    pub fn response_db(&self, f: f64, fs: f64) -> f64 {
        let w = 2.0 * PI * f / fs;
        let (c, s) = (w.cos(), w.sin());
        let nr = self.b0 + self.b1 * c;
        let ni = -self.b1 * s;
        let dr = 1.0 + self.a1 * c;
        let di = -self.a1 * s;
        let n = (nr * nr + ni * ni).max(1e-30);
        let d = (dr * dr + di * di).max(1e-30);
        10.0 * (n / d).log10()
    }

    /// Стационарное усиление на постоянном сигнале.
    pub fn dc_gain(&self) -> f64 {
        (self.b0 + self.b1) / (1.0 + self.a1)
    }
}

/// `(1 + sTc) / (1 + sTB)` — компенсатор «ведущей задержки» (transient gain reduction).
#[derive(Clone, Copy, Debug)]
pub struct LeadLag {
    b0: f64,
    b1: f64,
    a1: f64,
    x1: f64,
    y1: f64,
}

impl LeadLag {
    pub fn new(lead_ms: f64, lag_ms: f64, fs: f64) -> Self {
        let mut s = Self { b0: 1.0, b1: 0.0, a1: 0.0, x1: 0.0, y1: 0.0 };
        s.set(lead_ms, lag_ms, fs);
        s
    }

    /// `Tc = TB = 0` — сквозной проход (заводские значения блока). Один только `Tc` при `TB = 0` дал бы
    /// дифференцирующее звено, а билинейное преобразование незаписанной (несобственной) передаточной
    /// функции ставит полюс в `z = -1`; поэтому при `Tc > 0, TB = 0` берём `TB = Tc/20` — та же кривая
    /// в слышимой области, но полюс там, где он и должен быть.
    pub fn set(&mut self, lead_ms: f64, lag_ms: f64, fs: f64) {
        let tc = if lead_ms.is_finite() { lead_ms.max(0.0) } else { 0.0 } * 1e-3;
        let mut tb = if lag_ms.is_finite() { lag_ms.max(0.0) } else { 0.0 } * 1e-3;
        if tb <= 0.0 {
            if tc <= 0.0 {
                self.b0 = 1.0;
                self.b1 = 0.0;
                self.a1 = 0.0;
                return;
            }
            tb = tc / 20.0;
        }
        let c = 2.0 * tc * fs;
        let b = 2.0 * tb * fs;
        self.b0 = (1.0 + c) / (1.0 + b);
        self.b1 = (1.0 - c) / (1.0 + b);
        self.a1 = (1.0 - b) / (1.0 + b);
    }

    #[inline]
    pub fn step(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.b1 * self.x1 - self.a1 * self.y1;
        self.x1 = x;
        self.y1 = y;
        y
    }

    pub fn prime(&mut self, v: f64) {
        self.x1 = v;
        self.y1 = v;
    }

    pub fn reset(&mut self) {
        self.x1 = 0.0;
        self.y1 = 0.0;
    }

    pub fn response_db(&self, f: f64, fs: f64) -> f64 {
        let w = 2.0 * PI * f / fs;
        let (c, s) = (w.cos(), w.sin());
        let nr = self.b0 + self.b1 * c;
        let ni = -self.b1 * s;
        let dr = 1.0 + self.a1 * c;
        let di = -self.a1 * s;
        let n = (nr * nr + ni * ni).max(1e-30);
        let d = (dr * dr + di * di).max(1e-30);
        10.0 * (n / d).log10()
    }

    /// Стационарное усиление: компенсатор не меняет уровень, только форму переходных.
    pub fn dc_gain(&self) -> f64 {
        (self.b0 + self.b1) / (1.0 + self.a1)
    }
}

/// RMS-детектор с двумя постоянными времени: короткая сглаживает квадрат сигнала, длинная — это и есть
/// измерительная постоянная `TR` из описания блока.
#[derive(Clone, Copy, Debug)]
pub struct RmsEnv {
    sq: Lp1,
    sm: Lp1,
}

impl RmsEnv {
    pub fn new(fast_ms: f64, slow_ms: f64, fs: f64) -> Self {
        Self { sq: Lp1::new(1.0, fast_ms, fs), sm: Lp1::new(1.0, slow_ms, fs) }
    }

    pub fn set_times(&mut self, fast_ms: f64, slow_ms: f64, fs: f64) {
        self.sq.set(1.0, fast_ms, fs);
        self.sm.set(1.0, slow_ms, fs);
    }

    /// Возвращает средний квадрат; [`RmsEnv::db`] — уровень в дБ.
    #[inline]
    pub fn step(&mut self, x: f64) -> f64 {
        let ms = self.sq.step(x * x);
        self.sm.step(ms)
    }

    #[inline]
    pub fn rms(&self) -> f64 {
        self.sm.value().max(0.0).sqrt()
    }

    #[inline]
    pub fn db(&self) -> f64 {
        crate::to_db(self.rms())
    }

    pub fn reset(&mut self) {
        self.sq.reset();
        self.sm.reset();
    }
}

/// Цепочка задержки ровно на `d` отсчётов: кольцевой буфер, никаких аллокаций в траке.
#[derive(Clone, Debug)]
pub struct Ring {
    buf: Vec<f64>,
    i: usize,
    d: usize,
}

impl Ring {
    pub fn new(d: usize) -> Self {
        Self { buf: vec![0.0; d], i: 0, d }
    }

    #[inline]
    pub fn step(&mut self, x: f64) -> f64 {
        if self.d == 0 {
            return x;
        }
        let out = self.buf[self.i];
        self.buf[self.i] = x;
        self.i += 1;
        if self.i >= self.d {
            self.i = 0;
        }
        out
    }

    pub fn set_delay(&mut self, d: usize) {
        if d != self.d {
            self.d = d;
            self.buf = vec![0.0; d];
            self.i = 0;
        }
    }

    pub fn reset(&mut self) {
        self.buf.fill(0.0);
        self.i = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FS: f64 = 48_000.0;

    #[test]
    fn lp1_dc_gain_is_the_set_gain() {
        for (k, t) in [(1.0, 20.0), (300.0, 1.0), (0.15, 100.0)] {
            let f = Lp1::new(k, t, FS);
            assert!((f.dc_gain() - k).abs() < 1e-9, "k={k} t={t}: {}", f.dc_gain());
        }
    }

    #[test]
    fn lp1_with_zero_time_is_a_pure_gain() {
        let mut f = Lp1::new(2.5, 0.0, FS);
        assert_eq!(f.step(1.0), 2.5);
        assert_eq!(f.step(-0.5), -1.25);
        assert_eq!(f.step(0.0), 0.0);
    }

    #[test]
    fn lp1_step_response_reaches_the_target() {
        let mut f = Lp1::new(1.0, 20.0, FS);
        let mut y = 0.0;
        for _ in 0..(FS as usize) {
            y = f.step(1.0);
        }
        // 20 мс постоянная: за секунду (50 постоянных) остаток ~2e-22.
        assert!((y - 1.0).abs() < 1e-9, "{y}");
    }

    #[test]
    fn lp1_rolls_off_at_its_cutoff() {
        let f = Lp1::new(1.0, 20.0, FS);
        // fc = 1/(2 pi T) = 7,96 Гц: на fc должно быть -3,01 дБ, выше — спад.
        let fc = 1.0 / (2.0 * PI * 20e-3);
        assert!((f.response_db(fc, FS) + 3.01).abs() < 0.2, "{}", f.response_db(fc, FS));
        assert!(f.response_db(5000.0, FS) < -30.0, "{}", f.response_db(5000.0, FS));
        assert!(f.response_db(1.0, FS).abs() < 0.1);
    }

    #[test]
    fn leadlag_is_flat_at_dc_and_boosts_highs_when_lead_lags() {
        let passthrough = LeadLag::new(0.0, 0.0, FS);
        assert!((passthrough.dc_gain() - 1.0).abs() < 1e-12);
        assert!((passthrough.response_db(1000.0, FS)).abs() < 1e-12);

        // Tc = 10 мс против TB = 1 мс: на частотах много выше 1/(2 pi Tc) усиление равно Tc/TB = 10.
        let lead = LeadLag::new(10.0, 1.0, FS);
        assert!(lead.response_db(1.0, FS).abs() < 0.05, "не на постоянном: {}", lead.response_db(1.0, FS));
        let hi = lead.response_db(10_000.0, FS);
        assert!((hi - 20.0).abs() < 0.2, "подъём верхов {} дБ, ожидалось ~20", hi);
    }

    #[test]
    fn leadlag_reduces_highs_when_lag_leads() {
        // TB > Tc — это и есть «transient gain reduction»: резкие выбросы приглушаются.
        let lag = LeadLag::new(1.0, 10.0, FS);
        let hi = lag.response_db(10_000.0, FS);
        assert!((hi + 20.0).abs() < 0.2, "завал верхов {} дБ, ожидалось ~-20", hi);
    }

    #[test]
    fn rms_env_reads_a_sine_rms() {
        let mut e = RmsEnv::new(5.0, 20.0, FS);
        for i in 0..(FS as usize) {
            e.step((2.0 * std::f64::consts::PI * 1000.0 * i as f64 / FS).sin());
        }
        // синус амплитуды 1 -> RMS 0.7071 -> -3.01 дБ
        assert!((e.db() + 3.01).abs() < 0.05, "{}", e.db());
    }

    #[test]
    fn ring_delays_by_exactly_d() {
        let mut r = Ring::new(3);
        let mut out = Vec::new();
        for i in 0..6 {
            out.push(r.step(if i == 0 { 1.0 } else { 0.0 }));
        }
        assert_eq!(out, vec![0.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        let mut r0 = Ring::new(0);
        assert_eq!(r0.step(1.0), 1.0);
        let mut r1 = Ring::new(1);
        assert_eq!(vec![r1.step(1.0), r1.step(2.0), r1.step(0.0)], vec![0.0, 1.0, 2.0]);
    }
}
