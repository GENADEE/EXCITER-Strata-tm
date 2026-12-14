//! Сглаживание индикаторов: шкалы в окне рисуются не сырыми числами ядра, а следящими за ними.
//!
//! Ядро отдаёт измерение раз на блок (блок — это до 512 отсчётов, то есть до ~10 мс), и без звена
//! шкала делает полный прыжок на каждом блоке: стрелка `Vfd` дрожит в такт слогам, а шкала пика
//! падает за те же 50 мс, что и детектор в контуре. Ответ на «сделай индикаторы медленнее» — звено
//! с раздельной атакой и спадом: поднялся — показываем быстро, упало — держим и отпускаем медленно.
//!
//! Важная граница: это **только** индикаторы. Пиковый детектор внутри контура
//! (`excstrata_dsp::exciter::PEAK_RELEASE_S`) не тронут — он часть защиты по пику, и его замедление
//! изменило бы звук. Здесь меняется только то, что видит глаз.
//!
//! Звено живёт в аудио-потоке и считается раз на блок по фактической длительности блока, поэтому
//! индикатор одинаково выглядит и при 128, и при 2048 отсчётах буфера.

use crate::plugin::Meters;
use excstrata_dsp::exciter::ExciterStats;
use excstrata_dsp::FLOOR_DB;
use std::sync::atomic::Ordering;

/// Подъём обычных шкал (`Vfd`, наклон, запас, страж), мс. Быстрее 80 мс — и шкала снова начинает
/// дёргаться на слогах; медленнее — перестаёт показывать то, что контур делает с фразой.
pub const ATTACK_MS: f64 = 80.0;
/// Спад обычных шкал, мс. В четыре раза длиннее атаки: ухо помнит, сколько возбуждения было секунду
/// назад, и шкала, которая отпускает мгновенно, читается как мигалка.
pub const RELEASE_MS: f64 = 600.0;
/// Подъём шкалы пика, мс. Пик обязан показываться сразу: смысл шкалы в том, чтобы поймать самое
/// громкое место, а не сгладить его.
pub const PEAK_ATTACK_MS: f64 = 25.0;
/// Спад шкалы пика, мс. Полторы секунды — это почти «холд»: глаз успевает сравнить пики между
/// частями песни, вместо того чтобы смотреть, как стрелка падает вместе с детектором контура.
pub const PEAK_RELEASE_MS: f64 = 1500.0;

/// Однополюсное следящее звено с раздельной атакой и спадом, в той же единице, что и значение
/// (для всех наших шкал это дБ).
#[derive(Clone, Copy, Debug)]
pub struct Follower {
    value: f32,
    attack_ms: f64,
    release_ms: f64,
}

impl Follower {
    pub fn new(value: f32, attack_ms: f64, release_ms: f64) -> Self {
        Self { value, attack_ms, release_ms }
    }

    /// Встать в точку без перехода: старп, сброс и смена частоты дискретизации — это не движение
    /// стрелки, и «наезжать» на них не нужно.
    pub fn snap(&mut self, value: f32) {
        self.value = value;
    }

    /// Пройти `dt_s` секунд к цели и вернуть, что показывать.
    ///
    /// Нечисловое измерение (ядро такое умеет: пустой вход даёт `-inf` в дБ) в шкалу не тащится —
    /// стрелка просто остаётся где была, иначе NaN уехал бы по всему окну редактора.
    pub fn follow(&mut self, target: f32, dt_s: f64) -> f32 {
        if !target.is_finite() {
            return self.value;
        }
        let tau_ms = if (target - self.value) > 0.0 { self.attack_ms } else { self.release_ms };
        let dt = (dt_s * 1000.0).max(0.0);
        let alpha = 1.0 - (-dt / tau_ms).exp();
        self.value += (target - self.value) * alpha as f32;
        self.value
    }

    pub fn value(&self) -> f32 {
        self.value
    }
}

/// Все живые шкалы окна, кроме уставок (`Air target` и латентность — это не измерение, их показываем
/// как есть).
#[derive(Clone, Debug)]
pub struct MeterSmoother {
    drive: Follower,
    tilt: Follower,
    headroom: Follower,
    guard: Follower,
    sib_mid: Follower,
    peak: Follower,
}

impl Default for MeterSmoother {
    fn default() -> Self {
        Self::new()
    }
}

impl MeterSmoother {
    /// То же стартовое состояние, что у `Meters::default()`: возбуждения нет, измерители на полу.
    pub fn new() -> Self {
        let floor = FLOOR_DB as f32;
        Self {
            drive: Follower::new(0.0, ATTACK_MS, RELEASE_MS),
            tilt: Follower::new(floor, ATTACK_MS, RELEASE_MS),
            headroom: Follower::new(0.0, ATTACK_MS, RELEASE_MS),
            guard: Follower::new(0.0, ATTACK_MS, RELEASE_MS),
            sib_mid: Follower::new(floor, ATTACK_MS, RELEASE_MS),
            peak: Follower::new(floor, PEAK_ATTACK_MS, PEAK_RELEASE_MS),
        }
    }

    /// Поставить все шкалы на текущие числа ядра без перехода — для `initialize()` и `reset()`.
    pub fn snap(&mut self, s: &ExciterStats) {
        self.drive.snap(s.drive_db as f32);
        self.tilt.snap(s.tilt_db as f32);
        self.headroom.snap(s.headroom_db as f32);
        self.guard.snap(s.guard_db as f32);
        self.sib_mid.snap(s.sib_mid_db as f32);
        self.peak.snap(s.out_peak_db as f32);
    }

    /// Прогнать звенья на `dt_s` секунд и выложить результат в атомики индикаторов.
    pub fn publish(&mut self, s: &ExciterStats, dt_s: f64, meters: &Meters) {
        meters.drive_db.store(self.drive.follow(s.drive_db as f32, dt_s), Ordering::Relaxed);
        meters.tilt_db.store(self.tilt.follow(s.tilt_db as f32, dt_s), Ordering::Relaxed);
        meters.headroom_db.store(self.headroom.follow(s.headroom_db as f32, dt_s), Ordering::Relaxed);
        meters.guard_db.store(self.guard.follow(s.guard_db as f32, dt_s), Ordering::Relaxed);
        meters.sib_mid_db.store(self.sib_mid.follow(s.sib_mid_db as f32, dt_s), Ordering::Relaxed);
        meters.out_peak_db.store(self.peak.follow(s.out_peak_db as f32, dt_s), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK_S: f64 = 1.0 / 100.0; // блок ~480 отсчётов при 48 кГц — около 10 мс

    fn stats_with(drive_db: f64, peak_db: f64) -> ExciterStats {
        ExciterStats { drive_db, tilt_db: -8.0, headroom_db: 0.0, guard_db: 0.0, sib_mid_db: -10.0, out_peak_db: peak_db }
    }

    /// Смысл правки одной строкой: шкала не прыгает в цель за один блок.
    #[test]
    fn a_meter_does_not_jump_to_its_target_in_one_block() {
        let mut f = Follower::new(-60.0, ATTACK_MS, RELEASE_MS);
        let after_one_block = f.follow(0.0, BLOCK_S);
        // Атака 80 мс, блок 10 мс: пройдено 1 - e^(-0,125) = 11,8% пути, то есть ~7 дБ из 60.
        assert!(after_one_block < -6.0, "шкала уехала на {after_one_block} дБ за один блок");
        assert!(after_one_block > -55.0, "звено вообще не идёт к цели: {after_one_block}");
    }

    /// Подъём быстрее спада — то самое «медленнее»: упущенное шкала отпускает в несколько раз
    /// дольше, чем набирает.
    #[test]
    fn a_meter_rises_faster_than_it_falls() {
        let mut up = Follower::new(-60.0, ATTACK_MS, RELEASE_MS);
        let mut down = Follower::new(0.0, ATTACK_MS, RELEASE_MS);
        for _ in 0..10 {
            up.follow(-60.0, BLOCK_S);
            down.follow(-60.0, BLOCK_S);
        }
        // 100 мс на подъём и на спад: по атаке должно остаться ~36% расстояния, по спаду — ~85%.
        let risen = -60.0 - up.value();
        let fallen = down.value() - (-60.0);
        assert!(fallen > risen * 2.0, "спад {fallen} дБ не медленнее подъёма {risen} дБ");
    }

    /// Шкала пика держит пик: после того как измерение упало на 40 дБ, за 100 мс стрелка обязана
    /// опуститься меньше чем на 5 дБ (у ядра спад детектора — 50 мс, то есть там падение уже полное).
    #[test]
    fn the_peak_meter_holds_its_peak() {
        let mut p = Follower::new(-6.0, PEAK_ATTACK_MS, PEAK_RELEASE_MS);
        for _ in 0..10 {
            p.follow(-46.0, BLOCK_S);
        }
        let fell = -6.0 - p.value();
        assert!(fell < 5.0, "шкала пика отпустила на {fell:.1} дБ за 100 мс");
        assert!(fell > 0.5, "шкала пика совсем не отпускает: {fell}");
    }

    /// Но и не зависает: шкала пика с полуторасекундным спадом обязана доехать до числа ядра, иначе
    /// индикатор врёт. От 40 дБ до сотых долей это `ln(40/0,02)·1,5 с` — около четырнадцати секунд.
    #[test]
    fn a_meter_settles_to_the_core_value() {
        let mut p = Follower::new(-6.0, PEAK_ATTACK_MS, PEAK_RELEASE_MS);
        for _ in 0..1500 {
            p.follow(-46.0, BLOCK_S);
        }
        assert!((p.value() - (-46.0)).abs() < 0.02, "за 15 с шкала встала на {}", p.value());
    }

    /// Нечисловое измерение не должно утаскивать шкалу в NaN: пустой вход даёт `-inf`, а окно
    /// редактора читает эти числа как долю заполнения шкалы.
    #[test]
    fn a_non_finite_reading_leaves_the_needle_where_it_was() {
        let mut f = Follower::new(-20.0, ATTACK_MS, RELEASE_MS);
        assert_eq!(f.follow(f32::NEG_INFINITY, BLOCK_S), -20.0);
        assert_eq!(f.follow(f32::NAN, BLOCK_S), -20.0);
    }

    /// `publish` обязан доехать до чисел ядра и выложить их в атомики — иначе окно показывает
    /// старое, пока играет музыка.
    #[test]
    fn publish_reaches_the_core_numbers_after_a_few_seconds() {
        let meters = Meters::default();
        let mut sm = MeterSmoother::new();
        let s = stats_with(6.0, -3.0);
        for _ in 0..200 {
            sm.publish(&s, BLOCK_S, &meters);
        }
        assert!((meters.drive_db.load(Ordering::Relaxed) - 6.0).abs() < 0.05);
        assert!((meters.out_peak_db.load(Ordering::Relaxed) - (-3.0)).abs() < 0.05);
        assert!((meters.tilt_db.load(Ordering::Relaxed) - (-8.0)).abs() < 0.05);
    }

    /// Старп без перехода: `snap` ставит стрелки сразу на числа ядра.
    #[test]
    fn snap_starts_at_the_core_numbers_without_a_ramp() {
        let meters = Meters::default();
        let mut sm = MeterSmoother::new();
        let s = stats_with(6.0, -3.0);
        sm.snap(&s);
        sm.publish(&s, BLOCK_S, &meters);
        assert_eq!(meters.drive_db.load(Ordering::Relaxed), 6.0);
        assert_eq!(meters.out_peak_db.load(Ordering::Relaxed), -3.0);
    }
}
