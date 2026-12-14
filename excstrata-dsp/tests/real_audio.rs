//! Замеры на настоящем материале и по стоимости. Обычный набор тестов этого не делает: здесь нужны
//! внешние файлы и wall-clock, а они нестабильны. Запуск по требованию:
//!
//! ```text
//! cargo test -p excstrata-dsp --release --offline -- --ignored --nocapture
//! ```
//!
//! Читает `bench/in.raw` — сырой f32 little-endian, стерео, 48 кГц, чередование L,R (его делает
//! ffmpeg из wav) — и пишет `bench/out.raw` в том же формате, чтобы метрики eq-lab можно было снять
//! на входе и выходе одними и теми же числами.

use excstrata_dsp::exciter::{Exciter, ExciterConfig, ExciterStats};
use excstrata_dsp::{to_db, MAX_CHUNK};
use std::f64::consts::PI;
use std::path::Path;
use std::time::Instant;

const FS: f64 = 48_000.0;

fn read_raw(path: &Path) -> Vec<f32> {
    let bytes = std::fs::read(path).expect("не удалось прочитать in.raw");
    bytes
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

fn write_raw(path: &Path, samples: &[f32]) {
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for s in samples {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, bytes).expect("не удалось записать out.raw");
}

/// Амплитуда синусоиды на частоте `f` по Goertzel: ровно те же числа, что и в юнит-тестах ядра.
fn goertzel(x: &[f64], f: f64) -> f64 {
    let w = 2.0 * PI * f / FS;
    let c = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for &v in x {
        let s = v + c * s1 - s2;
        s2 = s1;
        s1 = s;
    }
    (s1 * s1 + s2 * s2 - c * s1 * s2).max(0.0).sqrt() / (x.len() as f64 * 0.5)
}

/// Наклон верхов в окне: энергия 10–20 кГц минус энергия 1–4 кГц, дБ. То же определение, что в
/// `eq-lab` (`air_tilt`), только суммируются отдельные бины, а не весь rfft.
fn air_tilt_db(window: &[f64]) -> f64 {
    let band = |lo: f64, hi: f64| {
        let mut sum = 0.0;
        let mut n = 0.0;
        let mut f = lo;
        while f <= hi {
            let m = goertzel(window, f);
            sum += m * m;
            n += 1.0;
            f += 20.0;
        }
        (sum / n).max(1e-24).sqrt()
    };
    20.0 * (band(10_000.0, 20_000.0) / band(1_000.0, 4_000.0).max(1e-12)).log10()
}

fn tilt_stats(x: &[f32]) -> (f64, f64) {
    let win = 4096;
    let mut vals = Vec::new();
    let mut i = 0;
    while i + win <= x.len() {
        let w: Vec<f64> = x[i..i + win].iter().map(|v| *v as f64).collect();
        vals.push(air_tilt_db(&w));
        i += win;
    }
    if vals.is_empty() {
        return (0.0, 0.0);
    }
    vals.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mean = vals.iter().sum::<f64>() / vals.len() as f64;
    (mean, vals[vals.len() / 2])
}

fn run(cfg: &ExciterConfig, l: &mut [f32], r: &mut [f32]) -> (f64, ExciterStats) {
    let mut d = Exciter::new(FS, cfg);
    let mut st = ExciterStats::default();
    let started = Instant::now();
    let mut i = 0;
    while i < l.len() {
        let m = (l.len() - i).min(MAX_CHUNK);
        d.process(&mut l[i..i + m], &mut r[i..i + m], cfg, &mut st);
        i += m;
    }
    (started.elapsed().as_secs_f64(), st)
}

/// Профиль возбуждения по всему материалу: контур ездит весь трек, и одна цифра в конце ничего не
/// показывает. Возвращает последние счётчики плюс ряды `Vfd` и `Vt` по блокам.
fn run_profile(cfg: &ExciterConfig, l: &mut [f32], r: &mut [f32]) -> (ExciterStats, Vec<f64>, Vec<f64>) {
    let mut d = Exciter::new(FS, cfg);
    let mut st = ExciterStats::default();
    let mut drive = Vec::new();
    let mut tilt = Vec::new();
    let mut i = 0;
    while i < l.len() {
        let m = (l.len() - i).min(MAX_CHUNK);
        d.process(&mut l[i..i + m], &mut r[i..i + m], cfg, &mut st);
        drive.push(st.drive_db);
        tilt.push(st.tilt_db);
        i += m;
    }
    (st, drive, tilt)
}

/// min, p10, медиана, p90, max.
fn spread(v: &[f64]) -> (f64, f64, f64, f64, f64) {
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let at = |p: f64| s[((s.len() as f64 * p) as usize).min(s.len() - 1)];
    (s[0], at(0.1), at(0.5), at(0.9), s[s.len() - 1])
}

// ---------- калибровка уставки по многим трекам (открытая точка №1 в HANDOFF.md) ----------

/// Один трек из манифеста `bench/calibration.txt`.
struct Track {
    label: String,
    l: Vec<f32>,
    r: Vec<f32>,
}

/// Ряды по блокам и сам обработанный сигнал: внешнюю метрику снимают по нему.
struct Rows {
    drive: Vec<f64>,
    tilt: Vec<f64>,
    guard: Vec<f64>,
    head: Vec<f64>,
    sib_mid: Vec<f64>,
    out_l: Vec<f32>,
    out_r: Vec<f32>,
}

impl Rows {
    fn peak_out(&self) -> f64 {
        self.out_l
            .iter()
            .chain(self.out_r.iter())
            .fold(0.0f32, |a, v| a.max(v.abs())) as f64
    }
    /// Доля блоков, где контур прижался к верхнему пределу (замеряется по статичному `Efmax`:
    /// переменный потолок умеет опускаться ниже, и это отдельная история).
    fn at_ceiling(&self, ceiling: f64) -> f64 {
        if self.drive.is_empty() {
            return 0.0;
        }
        self.drive.iter().filter(|v| **v >= ceiling - 0.05).count() as f64 * 100.0 / self.drive.len() as f64
    }
    fn at_floor(&self, floor: f64) -> f64 {
        if self.drive.is_empty() {
            return 0.0;
        }
        self.drive.iter().filter(|v| **v <= floor + 0.05).count() as f64 * 100.0 / self.drive.len() as f64
    }
    /// Доля блоков, где страж сибилянтов хоть что-то снял.
    fn guard_share(&self) -> f64 {
        if self.guard.is_empty() {
            return 0.0;
        }
        self.guard.iter().filter(|v| **v < -0.05).count() as f64 * 100.0 / self.guard.len() as f64
    }
}

/// Читает стерео-f32le (по 8 байт на кадр, L затем R).
fn read_stereo(path: &Path) -> (Vec<f32>, Vec<f32>) {
    let bytes = std::fs::read(path).expect("не удалось прочитать raw-срез");
    let mut l = Vec::with_capacity(bytes.len() / 8);
    let mut r = Vec::with_capacity(bytes.len() / 8);
    for c in bytes.chunks_exact(8) {
        l.push(f32::from_le_bytes([c[0], c[1], c[2], c[3]]));
        r.push(f32::from_le_bytes([c[4], c[5], c[6], c[7]]));
    }
    (l, r)
}

/// Манифест калибровки: `label<TAB>исходник<TAB>имя.raw`. Нет среза — трек пропускается и об этом
/// печатается: половина таблицы без одной строки выглядит как честная таблица.
fn manifest_tracks(dir: &Path) -> Vec<Track> {
    let path = dir.join("calibration.txt");
    let Ok(text) = std::fs::read_to_string(&path) else {
        eprintln!("нет манифеста {path:?}");
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let mut cols = line.split('\t');
        let label = cols.next().unwrap_or("").to_string();
        let _src = cols.next();
        let Some(raw) = cols.next() else { continue };
        let raw_path = dir.join(raw.trim());
        if !raw_path.exists() {
            eprintln!("нет среза {:?} — сначала bench\\make_slices.ps1", raw_path);
            continue;
        }
        let (l, r) = read_stereo(&raw_path);
        out.push(Track { label, l, r });
    }
    out
}

/// Профиль контура по всем блокам. Первые полсекунды — переходный процесс измерителя, в ряды не
/// попадают; обработанный сигнал возвращается целиком.
fn run_rows(cfg: &ExciterConfig, l: &[f32], r: &[f32]) -> Rows {
    let mut d = Exciter::new(FS, cfg);
    let mut st = ExciterStats::default();
    let mut rows = Rows {
        drive: Vec::new(),
        tilt: Vec::new(),
        guard: Vec::new(),
        head: Vec::new(),
        sib_mid: Vec::new(),
        out_l: l.to_vec(),
        out_r: r.to_vec(),
    };
    let mut i = 0;
    while i < rows.out_l.len() {
        let m = (rows.out_l.len() - i).min(MAX_CHUNK);
        d.process(&mut rows.out_l[i..i + m], &mut rows.out_r[i..i + m], cfg, &mut st);
        if i as f64 > FS * 0.5 {
            rows.drive.push(st.drive_db);
            rows.tilt.push(st.tilt_db);
            rows.guard.push(st.guard_db);
            rows.head.push(st.headroom_db);
            rows.sib_mid.push(st.sib_mid_db);
        }
        i += m;
    }
    rows
}

#[test]
#[ignore]
fn real_material_and_cost() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("bench");
    let input = dir.join("in.raw");
    if !input.exists() {
        eprintln!("нет файла {:?} — сначала сделайте его ffmpeg'ом", input);
        return;
    }
    let interleaved = read_raw(&input);
    let n = interleaved.len() / 2;
    let mut l = vec![0.0f32; n];
    let mut r = vec![0.0f32; n];
    for i in 0..n {
        l[i] = interleaved[2 * i];
        r[i] = interleaved[2 * i + 1];
    }
    let seconds = n as f64 / FS;
    println!("материал: {:.1} с, пик вход = {:.4}", seconds, l.iter().fold(0.0f32, |a, v| a.max(v.abs())));

    let cfg = ExciterConfig::default();
    let mut out_l = l.clone();
    let mut out_r = r.clone();
    let (cpu, st) = run(&cfg, &mut out_l, &mut out_r);
    println!(
        "контур (последний блок): Vfd = {:+.2} дБ, наклон {:+.2} дБ при уставке {:+.2} дБ, запас {:+.2} дБ, страж {:+.2} дБ",
        st.drive_db, st.tilt_db, cfg.target_db, st.headroom_db, st.guard_db
    );

    // Числа, которые попадают в `ALGORITHM.md` и `HANDOFF.md`, — медианы по всему файлу, а не
    // последний отсчёт: счётчики в ядре сглажены, и по одному блоку судить нельзя.
    let rows = run_rows(&cfg, &l, &r);
    let (dmin, d10, dmed, d90, dmax) = spread(&rows.drive);
    let (_tmin, _t10, tmed, _t90, _tmax) = spread(&rows.tilt);
    let (_hmin, _h10, hmed, _h90, _hmax) = spread(&rows.head);
    let (_gmin, _g10, gmed, _g90, gmax) = spread(&rows.guard);
    let guard_share = rows.guard.iter().filter(|v| **v < -0.05).count() as f64 * 100.0
        / rows.guard.len() as f64;
    println!(
        "контур (по всему файлу): Vfd медиана {dmed:+.2} дБ (min {dmin:+.2}, p10 {d10:+.2}, p90 {d90:+.2}, max {dmax:+.2}) | Vt медиана {tmed:+.2} при уставке {:+.2} дБ, рассогласование {:+.2} (по формуле {:+.2}) | на потолке {ceil:.1}% / на дне {floor:.1}% | запас медиана {hmed:+.2} | страж медиана {gmed:+.2}, max {gmax:+.2}, сработал на {gs:.1}% блоков",
        cfg.target_db,
        cfg.target_db - tmed,
        dmed * (1.0 / cfg.loop_gain + cfg.damp_gain),
        ceil = rows.at_ceiling(cfg.ef_max_db),
        floor = rows.at_floor(cfg.ef_min_db),
        gs = guard_share
    );

    let (mean_in, med_in) = tilt_stats(&l);
    let (mean_out, med_out) = tilt_stats(&out_l);
    println!("наклон верхов: вход {mean_in:+.2} дБ (медиана {med_in:+.2}), выход {mean_out:+.2} дБ (медиана {med_out:+.2})");
    println!(
        "пик вход {:+.2} дБFS -> выход {:+.2} дБFS (настоящий максимум по файлу; сглаженный детектор ядра показывает {:+.2} дБFS — по нему судить нельзя)",
        20.0 * (l.iter().fold(0.0f32, |a, v| a.max(v.abs())) as f64).max(1e-9).log10(),
        20.0 * (out_l.iter().fold(0.0f32, |a, v| a.max(v.abs())) as f64).max(1e-9).log10(),
        st.out_peak_db
    );

    let mut mix = Vec::with_capacity(2 * n);
    for i in 0..n {
        mix.push(out_l[i]);
        mix.push(out_r[i]);
    }
    write_raw(&dir.join("out.raw"), &mix);

    for os in [1usize, 2, 4, 8, 16] {
        let mut c = cfg;
        c.oversample = os;
        let mut tl = l.clone();
        let mut tr = r.clone();
        let (cpu, _) = run(&c, &mut tl, &mut tr);
        println!(
            "стоимость {os:>2}x: {:.1} мс на 1 с аудио, {:.2} нс/отсчёт, латентность {} отсчётов",
            cpu / seconds * 1000.0,
            cpu * 1e9 / (n as f64),
            Exciter::new(FS, &c).latency_samples()
        );
    }
    println!("всего за один прогон 4x: {:.1} мс CPU на {:.1} с аудио", cpu * 1000.0, seconds);
}

/// Те же числа, что проверяют юнит-тесты, но в виде отчёта: уровень фолдинга без oversampling и с ним,
/// работа стража и переменного потолка.
/// Распределение собственного измерителя плагина на настоящем материале. Возбуждение выключено
/// (`amount = 0`), чтобы мерить естественный наклон, а не результат контура: это тот самый `Vt`,
/// относительно которого ручка `Air target` — уставка.
#[test]
#[ignore]
fn internal_tilt_distribution() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("bench");
    let input = dir.join("in.raw");
    if !input.exists() {
        eprintln!("нет файла {:?}", input);
        return;
    }
    let interleaved = read_raw(&input);
    let n = interleaved.len() / 2;
    let mut l = vec![0.0f32; n];
    let mut r = vec![0.0f32; n];
    for i in 0..n {
        l[i] = interleaved[2 * i];
        r[i] = interleaved[2 * i + 1];
    }

    for split in [4000.0f64, 6000.0, 8000.0, 10_000.0] {
        let cfg = ExciterConfig {
            split_hz: split,
            amount: 0.0,
            oversample: 1,
            guard_on: false,
            headroom_link: false,
            target_db: 0.0,
            ..ExciterConfig::default()
        };
        let mut d = Exciter::new(FS, &cfg);
        let mut st = ExciterStats::default();
        let mut vals = Vec::new();
        let mut i = 0;
        while i < n {
            let m = (n - i).min(MAX_CHUNK);
            d.process(&mut l[i..i + m], &mut r[i..i + m], &cfg, &mut st);
            // первые полсекунды — переходный процесс измерителя, его не считаем
            if i as f64 > FS * 0.5 {
                vals.push(st.tilt_db);
            }
            i += m;
        }
        vals.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let q = |p: usize| vals[(vals.len() * p / 100).min(vals.len() - 1)];
        println!(
            "Vt при f_x = {:>5.0} Гц: медиана {:+.2} дБ, 10-й процентиль {:+.2}, 90-й {:+.2}, разброс {:.2} дБ",
            split,
            q(50),
            q(10),
            q(90),
            q(90) - q(10)
        );
    }
}

/// Сколько материала на самом деле можно добавить: контур упёрся в потолок, а наклон не двигается —
/// значит усиление «растения» (tanh-ветки) мало. Прогон по потолкам возбуждения, чтобы знать, где
/// растение начинает отдавать.
#[test]
#[ignore]
fn drive_sweep_on_real_material() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("bench");
    let input = dir.join("in.raw");
    if !input.exists() {
        eprintln!("нет файла {:?}", input);
        return;
    }
    let interleaved = read_raw(&input);
    let n = interleaved.len() / 2;
    let mut l0 = vec![0.0f32; n];
    let mut r0 = vec![0.0f32; n];
    for i in 0..n {
        l0[i] = interleaved[2 * i];
        r0[i] = interleaved[2 * i + 1];
    }
    println!("срез: наклон по внешней метрике {:+.2} дБ", tilt_stats(&l0).0);
    for ef_max in [11.5f64, 20.0, 30.0, 40.0] {
        for amount in [0.5f64, 1.0] {
            let cfg = ExciterConfig {
                target_db: -3.0,
                ef_max_db: ef_max,
                amount,
                oversample: 4,
                guard_on: false,
                headroom_link: false,
                ..ExciterConfig::default()
            };
            let mut l = l0.clone();
            let mut r = r0.clone();
            let (_, drive, tilt_row) = run_profile(&cfg, &mut l, &mut r);
            let peak = l.iter().fold(0.0f32, |a, v| a.max(v.abs()));
            let (dmin, d10, dmed, d90, dmax) = spread(&drive);
            let (_tmin, _t10, tmed, _t90, _tmax) = spread(&tilt_row);
            println!(
                "Efmax {:>4.1} дБ, Amount {:.0}%: Vfd медиана {:+6.2} дБ (min {:+.2}, p10 {:+.2}, p90 {:+.2}, max {:+.2}); Vt медиана {:+.2} дБ при уставке {:+.2} дБ; наклон по внешней метрике {:+.2} дБ; пик выхода {:+.2} дБFS",
                ef_max,
                amount * 100.0,
                dmed,
                dmin,
                d10,
                d90,
                dmax,
                tmed,
                cfg.target_db,
                tilt_stats(&l).0,
                20.0 * (peak as f64).max(1e-9).log10()
            );
        }
    }
}

#[test]
#[ignore]
fn report_key_numbers() {
    let n = (FS * 1.0) as usize;
    let mut input = vec![0.0f32; n];
    for i in 0..n {
        input[i] = (0.15 * (2.0 * PI * 2000.0 * i as f64 / FS).sin()
            + 0.3 * (2.0 * PI * 10_000.0 * i as f64 / FS).sin()) as f32;
    }
    let mut l1 = input.clone();
    let mut r1 = input.clone();
    let mut l4 = input.clone();
    let mut r4 = input.clone();
    let a = ExciterConfig {
        target_db: 20.0,
        amount: 1.0,
        oversample: 1,
        guard_on: false,
        headroom_link: false,
        ..ExciterConfig::default()
    };
    let mut b = a;
    b.oversample = 4;
    let (_, st1) = run(&a, &mut l1, &mut r1);
    let (_, st4) = run(&b, &mut l4, &mut r4);
    let tail = |x: &[f32]| -> Vec<f64> {
        let keep = (FS * 0.3) as usize;
        x[x.len() - keep..].iter().map(|v| *v as f64).collect()
    };
    let t1 = tail(&l1);
    let t4 = tail(&l4);
    let base = goertzel(&t1, 10_000.0);
    let a1 = goertzel(&t1, 18_000.0);
    let a4 = goertzel(&t4, 18_000.0);
    println!(
        "10 кГц, Vfd = {:+.1} дБ: фолдинг 30->18 кГц без oversampling {:+.1} дБн, при 4x {:+.1} дБн",
        st1.drive_db,
        20.0 * (a1 / base).log10(),
        20.0 * (a4 / base).max(1e-12).log10()
    );
    println!("латентность: 1x = 0, 4x = {} отсчётов", Exciter::new(FS, &b).latency_samples());

    // Страж сибилянтов и переменный потолок: на сколько контур сам снимает возбуждение.
    let mut hot = vec![0.0f32; (FS * 1.5) as usize];
    for i in 0..hot.len() {
        hot[i] = (0.15 * (2.0 * PI * 2000.0 * i as f64 / FS).sin()
            + 0.3 * (2.0 * PI * 7000.0 * i as f64 / FS).sin()) as f32;
    }
    let off = ExciterConfig { target_db: 7.0, amount: 1.0, oversample: 4, guard_on: false, headroom_link: false, ..ExciterConfig::default() };
    let mut on = off;
    on.guard_on = true;
    on.guard_db = 0.0;
    let mut hl = hot.clone();
    let mut hr = hot.clone();
    let mut gl = hot.clone();
    let mut gr = hot.clone();
    let (_, s_off) = run(&off, &mut hl, &mut hr);
    let (_, s_on) = run(&on, &mut gl, &mut gr);
    println!(
        "страж сибилянтов: без него Vfd = {:+.2} дБ, с ним {:+.2} дБ (сигнал стабилизации {:+.2} дБ)",
        s_off.drive_db, s_on.drive_db, s_on.guard_db
    );

    let mut over = vec![0.0f32; (FS * 1.5) as usize];
    for i in 0..over.len() {
        over[i] = (1.2 * (2.0 * PI * 2000.0 * i as f64 / FS).sin()
            + 0.05 * (2.0 * PI * 10_000.0 * i as f64 / FS).sin()) as f32;
    }
    let mut o1 = over.clone();
    let mut o2 = over.clone();
    let mut p1 = over.clone();
    let mut p2 = over.clone();
    let mut c1 = off;
    c1.target_db = 20.0;
    let mut c2 = c1;
    c2.headroom_link = true;
    let (_, s_ceil_off) = run(&c1, &mut o1, &mut o2);
    let (_, s_ceil_on) = run(&c2, &mut p1, &mut p2);
    println!(
        "переменный потолок при входе с пиком 1,2: без него Vfd = {:+.2} дБ, с ним {:+.2} дБ (запас {:+.2} дБ)",
        s_ceil_off.drive_db, s_ceil_on.drive_db, s_ceil_on.headroom_db
    );
    let _ = st4;
}

/// Калибровка уставки «Air target» по 12 разным трекам (открытая точка №1 в `HANDOFF.md`).
///
/// Критерий не «нравится ли одному треку», а то, что вообще-то делает замкнутый контур: он должен
/// выравнивать материал. Мера — разброс `Vt` **между треками**: если он меньше разброса
/// естественного наклона, контур работает; если сопоставим — контур просто даёт фиксированное
/// возбуждение. Второй критерий — регулятор не должен висеть на пределах `Efmin`/`Efmax`: на
/// пределе это уже не регулятор. Третий — страж сибилянтов не должен молчать всё время или,
/// наоборот, не съедать возбуждение на каждом треке.
#[test]
#[ignore]
fn calibrate_air_target_across_tracks() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("bench");
    let tracks = manifest_tracks(&dir);
    if tracks.is_empty() {
        eprintln!("калибровка пропущена: ни одного среза");
        return;
    }
    let base = ExciterConfig::default();
    let targets = [-9.0f64, -7.5, -6.0, -4.5, -3.0, -1.5, 0.0];
    // Статизм пропорционального контура: в равновесии target - Vt = Vfd * (1/Ka + Kf).
    let droop_coef = 1.0 / base.loop_gain + base.damp_gain;

    println!(
        "калибровка: {} треков по 60 с (срез с 35% длины); разделитель {:?}, oversample {}x, Amount {:.0}%, Ka {:.1}, Kf {:.2}, пределы {:+.1}..{:+.1} дБ",
        tracks.len(),
        base.split,
        base.oversample,
        base.amount * 100.0,
        base.loop_gain,
        base.damp_gain,
        base.ef_min_db,
        base.ef_max_db
    );
    println!("естественный наклон — при Amount 0% и 1x; контур — при заводских настройках, меняется только уставка");

    struct Agg {
        target: f64,
        vt: Vec<f64>,
        vfd: Vec<f64>,
        ceil: f64,
        floor: f64,
        guard: f64,
        ext_shift: Vec<f64>,
    }
    let mut agg: Vec<Agg> = targets
        .iter()
        .map(|t| Agg {
            target: *t,
            vt: Vec::new(),
            vfd: Vec::new(),
            ceil: 0.0,
            floor: 0.0,
            guard: 0.0,
            ext_shift: Vec::new(),
        })
        .collect();

    let mut nat_med = Vec::new();
    for t in &tracks {
        let nat_cfg = ExciterConfig {
            amount: 0.0,
            oversample: 1,
            guard_on: false,
            headroom_link: false,
            target_db: 0.0,
            ..base
        };
        let nat = run_rows(&nat_cfg, &t.l, &t.r);
        let (nmin, n10, nmed, n90, nmax) = spread(&nat.tilt);
        nat_med.push(nmed);
        let ext_in = tilt_stats(&t.l).0;
        println!(
            "\n{:<16} пик входа {:+.2} дБFS; внешняя метрика {:+.2} дБ; Vt естественно: медиана {:+.2} (min {:+.2}, p10 {:+.2}, p90 {:+.2}, max {:+.2})",
            t.label,
            to_db(t.l.iter().chain(t.r.iter()).fold(0.0f32, |a, v| a.max(v.abs())) as f64),
            ext_in,
            nmed,
            nmin,
            n10,
            n90,
            nmax
        );
        for (k, &target) in targets.iter().enumerate() {
            let cfg = ExciterConfig { target_db: target, ..base };
            let rows = run_rows(&cfg, &t.l, &t.r);
            let (dmin, d10, dmed, d90, dmax) = spread(&rows.drive);
            let (_a, _b, tmed, _c, _d) = spread(&rows.tilt);
            let ceil = rows.at_ceiling(cfg.ef_max_db);
            let floor = rows.at_floor(cfg.ef_min_db);
            let g = rows.guard_share();
            println!(
                "  уставка {:+5.1} дБ: Vfd медиана {:+6.2} (min {:+6.2}, p10 {:+6.2}, p90 {:+6.2}, max {:+6.2}) | Vt медиана {:+6.2}, рассогласование {:+.2} (по формуле {:+.2}) | потолок {ceil:4.1}% / дно {floor:4.1}% | страж {g:4.1}% | пик выхода {:+.2} дБFS",
                target,
                dmed,
                dmin,
                d10,
                d90,
                dmax,
                tmed,
                target - tmed,
                dmed * droop_coef,
                to_db(rows.peak_out())
            );
            let a = &mut agg[k];
            a.vt.push(tmed);
            a.vfd.push(dmed);
            a.ceil += ceil / tracks.len() as f64;
            a.floor += floor / tracks.len() as f64;
            a.guard += g / tracks.len() as f64;
            if (target - base.target_db).abs() < 1e-9 {
                a.ext_shift.push(tilt_stats(&rows.out_l).0 - ext_in);
            }
        }
    }

    println!("\n=== итог: разброс Vt между треками — это и есть работа контура ===");
    let (nmin, _n10, nmed, _n90, nmax) = spread(&nat_med);
    println!(
        "естественный Vt по трекам: медиана {:+.2}, [{:+.2} .. {:+.2}], разброс {:.2} дБ",
        nmed,
        nmin,
        nmax,
        nmax - nmin
    );
    for a in &agg {
        let (vmin, _v10, vmed, _v90, vmax) = spread(&a.vt);
        let (fmin, _f10, fmed, _f90, fmax) = spread(&a.vfd);
        let ext = if a.ext_shift.is_empty() {
            String::new()
        } else {
            let m = a.ext_shift.iter().sum::<f64>() / a.ext_shift.len() as f64;
            let (emin, _e10, _emed, _e90, emax) = spread(&a.ext_shift);
            format!(" | внешняя метрика: сдвиг в среднем {m:+.2} дБ [{emin:+.2} .. {emax:+.2}]")
        };
        println!(
            "уставка {:+5.1} дБ: Vt по трекам {:+6.2} [{:+6.2} .. {:+6.2}] разброс {:+5.2} дБ (естественный {:+5.2}) | Vfd по трекам {:+6.2} [{:+6.2} .. {:+6.2}] | потолок {:.1}% дно {:.1}% страж {:.1}%{ext}",
            a.target,
            vmed,
            vmin,
            vmax,
            vmax - vmin,
            nmax - nmin,
            fmed,
            fmin,
            fmax,
            a.ceil,
            a.floor,
            a.guard
        );
    }
}

/// Замер для двух следующих решений: где ставить порог стража сибилянтов (`guard_db`) и что плагин
/// делает с пиком на выходе.
///
/// Порог стража — это не «12 дБ, потому что так выглядит nicely»: он должен стоять там, где
/// полоса сибилянтов реально вылезает над серединой на материале. Иначе страж либо мёртв (порог
/// выше любого реального значения), либо работает постоянно и портит тембр. Поэтому сначала
/// распределение `vs - vm` по всем трекам, потом доли блоков выше кандидатов.
///
/// Пик — потому что счётчик пика в ядре сглажен, а хост видит настоящие отсчёты: тут считаем
/// максимум по всему файлу, отдельно для «проход без возбуждения» ( Amount 0, чтобы увидеть цену
/// самого разделителя и каскада) и для рабочего контура.
#[test]
#[ignore]
fn measure_guard_and_peaks_across_tracks() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("bench");
    let tracks = manifest_tracks(&dir);
    if tracks.is_empty() {
        eprintln!("замер пропущен: ни одного среза");
        return;
    }
    let base = ExciterConfig::default();
    let thresholds = [6.0f64, 8.0, 10.0, 12.0, 14.0];
    let targets = [-9.0f64, -6.0, -3.0];

    println!(
        "страж и пики: {} треков; пороги-кандидаты {:?} дБ; контур при уставках {:?} дБ, oversample {}x, Amount {:.0}%",
        tracks.len(),
        thresholds,
        targets,
        base.oversample,
        base.amount * 100.0
    );

    // Доли блоков выше порогов копим по трекам, чтобы в конце показать среднее по материалу.
    let mut share_nat = vec![0.0f64; thresholds.len()];
    let mut share_loop = vec![0.0f64; thresholds.len()];
    let mut peak_in_max = f64::NEG_INFINITY;
    let mut peak_bare_max = f64::NEG_INFINITY;
    let mut peak_loop: Vec<f64> = vec![f64::NEG_INFINITY; targets.len()];
    let mut gain_bare = Vec::new();
    let mut gain_loop: Vec<f64> = Vec::new();

    for t in &tracks {
        let pin = t.l.iter().chain(t.r.iter()).fold(0.0f32, |a, v| a.max(v.abs())) as f64;
        peak_in_max = peak_in_max.max(pin);

        let off = ExciterConfig {
            amount: 0.0,
            guard_on: false,
            headroom_link: false,
            target_db: 0.0,
            ..base
        };
        let bare = run_rows(&off, &t.l, &t.r);
        let (_a, _b, sb_med, _c, sb_max) = spread(&bare.sib_mid);
        println!(
            "\n{:<16} пик входа {:+.2} дБFS -> без возбуждения {:+.2} дБFS ({:+.2} дБ); vs-vm медиана {:+.2}, max {:+.2}",
            t.label,
            to_db(pin),
            to_db(bare.peak_out()),
            to_db(bare.peak_out()) - to_db(pin),
            sb_med,
            sb_max
        );
        gain_bare.push(to_db(bare.peak_out()) - to_db(pin));
        peak_bare_max = peak_bare_max.max(to_db(bare.peak_out()));
        for (k, th) in thresholds.iter().enumerate() {
            share_nat[k] += bare.sib_mid.iter().filter(|v| **v >= *th).count() as f64 * 100.0
                / bare.sib_mid.len() as f64
                / tracks.len() as f64;
        }

        for (j, &target) in targets.iter().enumerate() {
            let cfg = ExciterConfig { target_db: target, ..base };
            let rows = run_rows(&cfg, &t.l, &t.r);
            let (_a, _b, sl_med, _c, sl_max) = spread(&rows.sib_mid);
            let (_d, _e, _f, g90, gmax) = spread(&rows.drive);
            let line: Vec<String> = thresholds
                .iter()
                .enumerate()
                .map(|(k, th)| {
                    let s = rows.sib_mid.iter().filter(|v| **v >= *th).count() as f64 * 100.0
                        / rows.sib_mid.len() as f64;
                    share_loop[k] += s / tracks.len() as f64;
                    format!("{th:>4.0} дБ: {s:4.1}%")
                })
                .collect();
            let p = to_db(rows.peak_out());
            peak_loop[j] = peak_loop[j].max(p);
            gain_loop.push(p - to_db(pin));
            println!(
                "  уставка {:+5.1}: пик выхода {:+.2} дБFS ({:+.2} дБ к входу) | Vfd p90 {:+.2} max {:+.2} | vs-vm медиана {:+.2} max {:+.2} | страж сработал бы на: {}",
                target,
                p,
                p - to_db(pin),
                g90,
                gmax,
                sl_med,
                sl_max,
                line.join(", ")
            );
        }
    }

    println!("\n=== итог ===");
    for (k, th) in thresholds.iter().enumerate() {
        println!(
            "порог {th:>4.0} дБ: без возбуждения страж задел бы {nat:5.1}% блоков, с контуром {lp:5.1}%",
            nat = share_nat[k],
            lp = share_loop[k]
        );
    }
    println!(
        "пики: худший вход {:+.2} дБFS; без возбуждения худший выход {:+.2} дБFS (сдвиг в среднем {:+.2} дБ)",
        peak_in_max,
        peak_bare_max,
        gain_bare.iter().sum::<f64>() / gain_bare.len() as f64
    );
    for (j, &target) in targets.iter().enumerate() {
        println!(
            "уставка {:+5.1}: худший выход {:+.2} дБFS, сдвиг пика в среднем {:+.2} дБ",
            target,
            peak_loop[j],
            gain_loop.iter().sum::<f64>() / gain_loop.len() as f64
        );
    }
}

/// Разбор двух чисел защиты по пику: где ставить потолок (`ceiling_db`) и с каким усилением (`ceiling_gain`).
/// Плюс распределение `vs - vm` по процентилям — по нему видно, где на настоящем материале кончается
/// «нормальная» полоса сибилянтов и начинается то, ради чего страж вообще нужен.
///
/// Пропорциональная защита по пику не может удержать уровень: она останавливается там, где
/// `Efmax - Vfd = Kp·(потолок - пик)`. Значит либо мириться с тем, что пик стоит выше потолка,
/// либо опускать сам потолок, либо брать `Kp` больше. Здесь как раз видно, чем это платится:
/// вместе с пиком падает и `Vfd`, то есть эффект становится слабее на горячем материале.
#[test]
#[ignore]
fn sweep_headroom_and_guard() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("bench");
    let tracks = manifest_tracks(&dir);
    if tracks.is_empty() {
        eprintln!("разбор пропущен: ни одного среза");
        return;
    }
    let base = ExciterConfig::default();
    let thresholds = [0.0f64, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0];
    // (потолок дБFS, Kp)
    let variants = [
        (-0.17f64, 4.0f64),
        (-0.17, 8.0),
        (-0.17, 16.0),
        (-1.5, 4.0),
        (-1.5, 8.0),
        (-3.0, 4.0),
        (-3.0, 8.0),
    ];

    println!(
        "разбор защиты: {} треков, уставка {:+.1} дБ, oversample {}x, Amount {:.0}%; варианты (потолок дБFS, Kp) {:?}",
        tracks.len(),
        base.target_db,
        base.oversample,
        base.amount * 100.0,
        variants
    );

    let mut share = vec![0.0f64; thresholds.len()];
    let mut worst = vec![f64::NEG_INFINITY; variants.len()];
    let mut shift = vec![Vec::new(); variants.len()];
    let mut vt_med = vec![Vec::new(); variants.len()];
    let mut vfd_med = vec![Vec::new(); variants.len()];
    let mut ceil_share = vec![0.0f64; variants.len()];

    for t in &tracks {
        let pin = to_db(t.l.iter().chain(t.r.iter()).fold(0.0f32, |a, v| a.max(v.abs())) as f64);
        let off = ExciterConfig {
            amount: 0.0,
            guard_on: false,
            headroom_link: false,
            target_db: 0.0,
            oversample: 1,
            ..base
        };
        let bare = run_rows(&off, &t.l, &t.r);
        let mut s = bare.sib_mid.to_vec();
        s.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let at = |p: f64| s[((s.len() as f64 * p) as usize).min(s.len() - 1)];
        print!(
            "\n{:<16} vs-vm: медиана {:+.2}, p90 {:+.2}, p99 {:+.2}, max {:+.2} | пороги:",
            t.label,
            at(0.5),
            at(0.9),
            at(0.99),
            s[s.len() - 1]
        );
        for (k, th) in thresholds.iter().enumerate() {
            let sh = s.iter().filter(|v| **v >= *th).count() as f64 * 100.0 / s.len() as f64;
            share[k] += sh / tracks.len() as f64;
            print!(" {th:>3.0}дБ {sh:4.1}%");
        }
        print!(" || защита:");

        for (j, &(cd, cg)) in variants.iter().enumerate() {
            let cfg = ExciterConfig {
                ceiling_db: cd,
                ceiling_gain: cg,
                ..base
            };
            let rows = run_rows(&cfg, &t.l, &t.r);
            let p = to_db(rows.peak_out());
            worst[j] = worst[j].max(p);
            shift[j].push(p - pin);
            vt_med[j].push(spread(&rows.tilt).2);
            vfd_med[j].push(spread(&rows.drive).2);
            ceil_share[j] += rows.at_ceiling(cfg.ef_max_db) / tracks.len() as f64;
            print!(" {:+.2}", p);
        }
        println!();
    }

    println!("\n=== страж: среднее по 12 трекам ===");
    for (k, th) in thresholds.iter().enumerate() {
        println!("порог {th:>3.0} дБ: blocks above {sh:5.1}%", sh = share[k]);
    }
    println!("\n=== защита по пику: среднее по 12 трекам ===");
    for (j, &(cd, cg)) in variants.iter().enumerate() {
        let sh = shift[j].iter().sum::<f64>() / shift[j].len() as f64;
        println!(
            "потолок {cd:+.2} дБFS, Kp {cg:4.1}: худший выход {worst:+.2} дБFS, сдвиг пика {sh:+.2} дБ | Vt медиана {vt:+.2}, Vfd медиана {vfd:+.2} | на потолке {c:4.1}%",
            worst = worst[j],
            vt = spread(&vt_med[j]).2,
            vfd = spread(&vfd_med[j]).2,
            c = ceil_share[j]
        );
    }
}
