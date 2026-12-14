//! Сам плагин: ручки внутрь, `Exciter` наружу, плюс индикаторы для хоста.

use crate::live::LiveEdits;
use crate::params::ExciterParams;
use excstrata_dsp::exciter::{Exciter, ExciterStats};
use excstrata_dsp::MAX_CHUNK;
use nih_plug::prelude::*;
use std::num::NonZeroU32;
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// Что аудио-поток публикует для индикаторов: по атомику на число, аудио-поток никогда не ждёт GUI.
#[derive(Debug)]
pub struct Meters {
    /// `Vfd`: сколько возбуждения дал контур (0 дБ = возбуждения нет).
    pub drive_db: AtomicF32,
    /// Измеренный наклон верхов: полоса выше `Exciter from` минус середина 1–4 кГц.
    pub tilt_db: AtomicF32,
    /// Ручка `Air target`, рядом с ней видно, где сейчас фактический наклон.
    pub target_db: AtomicF32,
    pub headroom_db: AtomicF32,
    /// Сколько снял страж сибилянтов (0 = молчит).
    pub guard_db: AtomicF32,
    /// Сырое измерение стража: полоса сибилянтов 5–9 кГц минус середина 1–4 кГц, дБ, до всякой
    /// отсечки. Без него индикатор стража показывает только «снял/не снял» и непонятно, молчит страж
    /// или ему просто нечего ловить.
    pub sib_mid_db: AtomicF32,
    pub out_peak_db: AtomicF32,
    pub latency: AtomicF32,
}

impl Default for Meters {
    fn default() -> Self {
        Self {
            drive_db: AtomicF32::new(0.0),
            tilt_db: AtomicF32::new(excstrata_dsp::FLOOR_DB as f32),
            target_db: AtomicF32::new(0.0),
            headroom_db: AtomicF32::new(0.0),
            guard_db: AtomicF32::new(0.0),
            sib_mid_db: AtomicF32::new(excstrata_dsp::FLOOR_DB as f32),
            out_peak_db: AtomicF32::new(excstrata_dsp::FLOOR_DB as f32),
            latency: AtomicF32::new(0.0),
        }
    }
}

pub struct ExcStrata {
    params: Arc<ExciterParams>,
    /// Значения, которые редактор послал хосту и ещё не получил обратно. Аудио-тракт держит их, пока
    /// хост не подтвердит правку, — иначе ручка в окне уезжает, а звук стоит на старом месте.
    live: Arc<LiveEdits>,
    dsp: Exciter,
    stats: ExciterStats,
    meters: Arc<Meters>,
    /// Индикаторы сглаживаются здесь, а не в ядре: см. [`crate::meters`]. Звено знает длительность
    /// блока и частоту дискретизации, поэтому стрелки одинаково ездят при любом размере буфера.
    meters_sm: crate::meters::MeterSmoother,
    fs: f64,
    /// Что последний раз сообщили хосту: сообщаем только при изменении.
    reported_latency: u32,
    /// Запас для моно-раскладки: граф стерео, второй канал — тишина.
    mono_l: [f32; MAX_CHUNK],
    mono_r: [f32; MAX_CHUNK],
}

impl Default for ExcStrata {
    fn default() -> Self {
        let params = Arc::new(ExciterParams::default());
        let cfg = params.to_config(&LiveEdits::new());
        Self {
            params,
            live: Arc::new(LiveEdits::new()),
            // Заменяется на настоящую частоту в `initialize()`; здесь важно, чтобы значение было
            // корректным.
            dsp: Exciter::new(48_000.0, &cfg),
            stats: ExciterStats::default(),
            meters: Arc::new(Meters::default()),
            meters_sm: crate::meters::MeterSmoother::new(),
            fs: 48_000.0,
            reported_latency: u32::MAX,
            mono_l: [0.0; MAX_CHUNK],
            mono_r: [0.0; MAX_CHUNK],
        }
    }
}

impl Plugin for ExcStrata {
    const NAME: &'static str = "Exciter-Strata";
    const VENDOR: &'static str = "Strata";
    const URL: &'static str = "";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(2),
            main_output_channels: NonZeroU32::new(2),
            ..AudioIOLayout::const_default()
        },
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(1),
            main_output_channels: NonZeroU32::new(1),
            ..AudioIOLayout::const_default()
        },
    ];

    // Контур и так считает по одному значению на отсчёт, а коэффициенты пересчитываются раз на блок:
    // точная до отсчёта доставка автоматизации ушла бы на второй пересчёт того же самого.
    const SAMPLE_ACCURATE_AUTOMATION: bool = false;

    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn initialize(
        &mut self,
        _audio_io_layout: &AudioIOLayout,
        buffer_config: &BufferConfig,
        context: &mut impl InitContext<Self>,
    ) -> bool {
        let cfg = self.params.to_config(&self.live);
        self.fs = buffer_config.sample_rate.max(1.0) as f64;
        self.dsp = Exciter::new(self.fs, &cfg);
        // Новое состояние DSP — старые щелчки против него не в счёт.
        self.live.clear();
        // Индикаторы тоже начинают с нуля, а не доезжают до старых чисел: иначе после смены частоты
        // дискретизации стрелки едут через всё окно.
        self.meters_sm = crate::meters::MeterSmoother::new();
        let latency = self.dsp.latency_samples() as u32;
        context.set_latency_samples(latency);
        self.reported_latency = latency;
        self.meters.latency.store(latency as f32, Ordering::Relaxed);
        true
    }

    fn reset(&mut self) {
        let cfg = self.params.to_config(&self.live);
        self.dsp.reset(&cfg);
        // Ядро обнулилось — и стрелки начинают заново, а не едут из старого состояния.
        self.meters_sm = crate::meters::MeterSmoother::new();
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        // Припаркованные значения редактора главнее, пока не пришла хостовская: сверять надо до
        // сборки конфига, чтобы изменение, приехавшее в этом же блоке, в него уже попало.
        self.params.sync_live(&self.live);
        let cfg = self.params.to_config(&self.live);
        // Латентность зависит от фактора oversampling: хост обязан узнать каждый раз, иначе таймлайн
        // поедет относительно того, что мы действительно выдаём.
        self.dsp.set_config(&cfg);
        let latency = self.dsp.latency_samples() as u32;
        if latency != self.reported_latency {
            context.set_latency_samples(latency);
            self.reported_latency = latency;
            self.meters.latency.store(latency as f32, Ordering::Relaxed);
        }

        let Self { dsp, stats, meters, meters_sm, fs, mono_l, mono_r, .. } = self;
        let mut frames = 0usize;

        for (_block_index, mut block) in buffer.iter_blocks(MAX_CHUNK) {
            let n = block.samples();
            frames += n;
            if block.channels() >= 2 {
                let mut channels = block.iter_mut();
                let (Some(l), Some(r)) = (channels.next(), channels.next()) else {
                    let mut channels = block.iter_mut();
                    for channel in channels.by_ref() {
                        channel.fill(0.0);
                    }
                    continue;
                };
                dsp.process(l, r, &cfg, stats);
            } else {
                let mut channels = block.iter_mut();
                let Some(channel) = channels.next() else { continue };
                for i in 0..n {
                    mono_l[i] = channel[i];
                    mono_r[i] = 0.0;
                }
                dsp.process(&mut mono_l[..n], &mut mono_r[..n], &cfg, stats);
                for i in 0..n {
                    channel[i] = mono_l[i];
                }
            }
        }

        // Измерения ядра идут в шкалы через звено с раздельной атакой и спадом — ответ на «сделай
        // индикаторы медленнее» (см. [`crate::meters`]). Звено знает длительность блока, поэтому при
        // 128 и при 2048 отсчётах стрелки едут одинаково.
        let s = *stats;
        meters_sm.publish(&s, frames as f64 / *fs, meters);
        // Уставки — не измерение: их показываем как есть, без сглаживания.
        meters.target_db.store(cfg.target_db as f32, Ordering::Relaxed);

        ProcessStatus::Normal
    }

    /// Редактор. Индикаторы читаются из `meters` напрямую: аудио-поток их только пишет.
    fn editor(&mut self, _async_executor: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        crate::editor::create(self.params.clone(), self.live.clone(), self.meters.clone())
    }
}

impl ClapPlugin for ExcStrata {
    const CLAP_ID: &'static str = "com.strata.exciter-strata";
    const CLAP_DESCRIPTION: Option<&'static str> =
        Some("Closed-loop HF exciter: the drive is set by a regulator, not by a knob");
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[
        ClapFeature::AudioEffect,
        ClapFeature::Distortion,
        ClapFeature::Equalizer,
        ClapFeature::Mastering,
        ClapFeature::Stereo,
        ClapFeature::Mono,
    ];
}

impl Vst3Plugin for ExcStrata {
    /// Отличается от всех остальных наших плагинов: два плагина с одним class id в одной папке — это
    /// способ заставить хост загрузить не тот.
    const VST3_CLASS_ID: [u8; 16] = *b"StrataAvrExc0001";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[
        Vst3SubCategory::Fx,
        Vst3SubCategory::Distortion,
        Vst3SubCategory::Eq,
        Vst3SubCategory::Mastering,
        Vst3SubCategory::Custom("strata:saturation"),
    ];
}

nih_export_clap!(ExcStrata);
nih_export_vst3!(ExcStrata);
