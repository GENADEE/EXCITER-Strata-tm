//! LiveEdits: щелчок в нашем окне слышен с того же кадра, в котором он случился.
//!
//! Перенесено один в один из ветки MB-Limiter (`MB-Limiter-Strata\mbstrata\src\live.rs`, разбор
//! 12.11.2026) — там этот слой уже починил дёрганье ручки в Cubase 14, и изобретать его заново здесь
//! смысла нет. Ниже — тот же договор, пересказанный по-русски, потому что дальше его придётся
//! править под наш набор ручек.
//!
//! nih-plug гонит каждое изменение через хост (`ParamSetter`), а хост сам решает, когда это значение
//! вернётся на аудио-поток. Большинство отвечает на следующем блоке, некоторые позже, а хост, который
//! ставит параметр на запись автоматизации, вообще может молчать долго. Результат: ручка в нашем окне
//! уехала, а звук остался где был.
//!
//! Поэтому редактор паркует своё значение ещё и здесь, и аудио-тракт держит припаркованное значение,
//! пока не появится хостовское.
//!
//! Вот тут и вся сложность: измерить «появилось» одним штампом нельзя. Пока хост не ответил, параметр
//! держит то значение, которое было *до* нашей правки; если сравнивать только с тем, что мы послали,
//! «хост ещё не ответил» неотличимо от «хост отказался», и парковка умирает на первом же блоке после
//! щелчка. Это и был баг Cubase 14, замеренный 12.11.2026: на правку из GUI он отвечает тем, что
//! возвращает наше значение через `ProcessData.input_param_changes` на блок позже, и ни разу не вызывает
//! `IComponent::setParameter` (ноль таких строк в журнале за всю сессию). Значит, блок сразу после
//! каждого щелчка всё ещё несёт старое значение и сбрасывал парковку. Ручка крутилась и возвращалась
//! назад на следующем кадре.
//!
//! Поэтому слот парковки помнит три числа: обычное значение, которое хочет редактор, нормализованное,
//! которое мы послали, и нормализованное значение хоста в момент отправки. Второе число узнаёт наш же
//! ответ, третье отделяет «хост ещё не ответил» от «хост ответил другим». Парковка снимается, когда
//! хост сообщает то, что мы послали (подтверждение: сам параметр теперь несёт наше значение, накладка
//! отработала), либо когда сообщает что-то, не похожее ни на то ни на другое, — значит параметр тронул
//! сам хост: автоматизация, отмена, ручка в его собственном микшере. Пока хост сообщает значение до
//! правки, он просто ещё не ответил, и парковка остаётся. Это весь договор: наш щелчок главный, пока
//! хост не сказал обратное, а «молчание» — не «обратное».
//!
//! Накладка никогда не пишет в сами параметры, поэтому представление хоста о состоянии остаётся единственным
//! состоянием, которое сохраняется, вспоминается и автоматизируется.

use std::sync::atomic::{AtomicU32, Ordering};

/// Ручка, для которой накладка может держать значение. Индекс — слот в [`LiveEdits`]; и редактор, и
/// аудио-тракт называют слоты этим перечислением, поэтому разойтись они не могут.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Bypass,
    /// `Exciter from`
    Split,
    /// `Air target`
    Target,
    Amount,
    OutGain,
    Ka,
    Ta,
    Tr,
    Tc,
    Tb,
    Te,
    Kf,
    Tf,
    EfMin,
    EfMax,
    Ceiling,
    CeilingGain,
    HeadroomLink,
    GuardOn,
    GuardDb,
    Oversample,
}

/// Все ручки плагина одним списком — см. `index()`; тест `slots_are_unique_and_fit` следит, чтобы
/// список ручек и число слотов не разъехались.
pub const NUM_SLOTS: usize = 21;

impl Slot {
    pub fn index(self) -> usize {
        use Slot::*;
        match self {
            Bypass => 0,
            Split => 1,
            Target => 2,
            Amount => 3,
            OutGain => 4,
            Ka => 5,
            Ta => 6,
            Tr => 7,
            Tc => 8,
            Tb => 9,
            Te => 10,
            Kf => 11,
            Tf => 12,
            EfMin => 13,
            EfMax => 14,
            Ceiling => 15,
            CeilingGain => 16,
            HeadroomLink => 17,
            GuardOn => 18,
            GuardDb => 19,
            Oversample => 20,
        }
    }
}

/// «Здесь ничего не припарковано». `u32::MAX` раскладывается в NaN-подобный узор, а не в значение,
/// которое может выдать какой-либо диапазон параметра, поэтому с реальным усилением, временем или
/// частотой он не столкнётся.
const NONE: u32 = u32::MAX;

/// Насколько близко должны лежать два нормализованных значения, чтобы считаться одним и тем же.
/// Параметры носят f32, а хост гоняет значение через своё превращение в обычное и обратно, поэтому
/// точное сравнение прочло бы удачное эхо как отказ. 1e-6 от шкалы — это 3·10⁻⁵ дБ на 30-дБном
/// диапазоне ручки и сотые доли миллисекунды наверху релиза: и то, и другое далеко за пределами того,
/// до чего есть дело уху и DSP, и оба заметно выше шума, который добавляет круг «обычное ↔ нормализованное».
const EPS: f32 = 1e-6;

/// Три слова на слот: обычное значение, которого хочет редактор, нормализованное, отправленное хосту,
/// и нормализованное значение самого хоста в момент отправки. Второе слово узнаёт наше же изменение,
/// возвращающееся обратно; третье — то, по чему отличают «хост ещё не ответил» от «хост ответил другое».
pub struct LiveEdits {
    words: Vec<[AtomicU32; 3]>,
}

impl std::fmt::Debug for LiveEdits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let parked = (0..self.words.len()).filter(|s| self.plain(*s).is_some()).count();
        write!(f, "LiveEdits({parked} of {} parked)", self.words.len())
    }
}

impl LiveEdits {
    pub fn new() -> Self {
        let mut words = Vec::with_capacity(NUM_SLOTS);
        for _ in 0..NUM_SLOTS {
            words.push([
                AtomicU32::new(NONE),
                AtomicU32::new(NONE),
                AtomicU32::new(NONE),
            ]);
        }
        Self { words }
    }

    /// Редактор изменил этот параметр: держать значение, пока не придёт хостовская версия.
    ///
    /// `host_before` — нормализованное значение самого параметра, прочитанное *до* отправки изменения.
    /// Именно с ним `sync` сравнивает, чтобы отличить «хост ещё не ответил» от «хост перехватил».
    pub fn park(&self, slot: usize, plain: f32, sent_normalized: f32, host_before: f32) {
        let w = &self.words[slot];
        // Порядок важен ровно в одном: читатель не должен увидеть новое значение со старыми штампами,
        // поэтому слово со значением пишется последним.
        w[2].store(host_before.to_bits(), Ordering::Relaxed);
        w[1].store(sent_normalized.to_bits(), Ordering::Relaxed);
        w[0].store(plain.to_bits(), Ordering::Relaxed);
    }

    /// Припаркованное обычное значение, если оно есть.
    pub fn plain(&self, slot: usize) -> Option<f32> {
        let bits = self.words[slot][0].load(Ordering::Relaxed);
        if bits == NONE {
            None
        } else {
            Some(f32::from_bits(bits))
        }
    }

    /// Вызывается раз на блок из аудио-тракта с тем, что хост сейчас сообщает для этого параметра.
    ///
    /// Три ответа, и третий — та причина, по которой эта функция существует:
    /// - хост сообщает то, что мы послали → подтверждение, парковка снимается, потому что теперь наше
    ///   значение несёт сам параметр;
    /// - хост сообщает значение, которое не похоже ни на посланное, ни на то, что было до правки →
    ///   параметр тронул сам хост, и дальше главным становится он;
    /// - хост всё ещё сообщает значение до правки → он ещё не ответил, и парковка остаётся.
    ///
    /// Слова читаются по отдельности, поэтому парковка, пришедшая между чтениями, может стоить одного
    /// лишнего блока старого значения в любую сторону. Один блок — 64 отсчётов на самом маленьком
    /// буфере, какой использует хост: это не щелчок, а альтернатива — блокировка на аудио-потоке.
    pub fn sync(&self, slot: usize, host_normalized: f32) {
        let w = &self.words[slot];
        let bits = w[0].load(Ordering::Relaxed);
        if bits == NONE {
            return;
        }
        let sent = f32::from_bits(w[1].load(Ordering::Relaxed));
        let before = f32::from_bits(w[2].load(Ordering::Relaxed));

        let confirmed = (host_normalized - sent).abs() <= EPS;
        let untouched = (host_normalized - before).abs() <= EPS;
        if confirmed || !untouched {
            if confirmed || crate::diag::on() {
                crate::diag::note(&format!(
                    "[live] {} slot {slot} dropped: host {host_normalized:.6}, sent {sent:.6}, before {before:.6}",
                    if confirmed { "confirmed" } else { "host override" }
                ));
            }
            self.clear_slot(slot);
        }
    }

    /// Снять парковку одного слота. Три слова идут в том же порядке, в котором были записаны.
    fn clear_slot(&self, slot: usize) {
        let w = &self.words[slot];
        w[2].store(NONE, Ordering::Relaxed);
        w[1].store(NONE, Ordering::Relaxed);
        w[0].store(NONE, Ordering::Relaxed);
    }

    /// Забыть всё. Нужно при сбросе и при повторной инициализации плагина, чтобы несвежий щелчок не
    /// пережил то состояние, против которого был сделан.
    pub fn clear(&self) {
        for slot in 0..self.words.len() {
            self.clear_slot(slot);
        }
    }
}

impl Default for LiveEdits {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Каждый слот занят ровно один раз, и все зарезервированные слоты кем-то заняты. Именно за этим
    /// тестом надо следить, когда в `params.rs` приезжает или уезжает ручка.
    #[test]
    fn slots_are_unique_and_fit() {
        let all = [
            Slot::Bypass,
            Slot::Split,
            Slot::Target,
            Slot::Amount,
            Slot::OutGain,
            Slot::Ka,
            Slot::Ta,
            Slot::Tr,
            Slot::Tc,
            Slot::Tb,
            Slot::Te,
            Slot::Kf,
            Slot::Tf,
            Slot::EfMin,
            Slot::EfMax,
            Slot::Ceiling,
            Slot::CeilingGain,
            Slot::HeadroomLink,
            Slot::GuardOn,
            Slot::GuardDb,
            Slot::Oversample,
        ];
        let mut used = vec![None; NUM_SLOTS];
        for s in all {
            let i = s.index();
            assert!(i < NUM_SLOTS, "слот {i} вне диапазона {NUM_SLOTS}");
            assert!(used[i].is_none(), "слот {i} занят дважды");
            used[i] = Some(s);
        }
        assert_eq!(all.len(), NUM_SLOTS, "{} слотов объявлено, {NUM_SLOTS} зарезервировано", all.len());
        assert!(used.iter().all(|s| s.is_some()), "зарезервированный слот никем не занят");
    }

    /// Тот самый регресс, из-за которого весь слой: хост ещё не ответил, поэтому параметр держит
    /// значение до щелчка. Если сравнивать только с посланным, именно здесь припаркованное значение
    /// и умирало — на блок после щелчка, ещё до эха хоста, — и ручка возвращалась назад. Замерено в
    /// Cubase 14 12.11.2026: хост отвечает на блок позже, и блок сразу после щелчка всегда ещё несёт
    /// старое значение.
    #[test]
    fn a_parked_value_survives_a_host_that_has_not_answered_yet() {
        let live = LiveEdits::new();
        let slot = Slot::Target.index();
        assert_eq!(live.plain(slot), None);

        // −6,0 дБ посланы как 0,90; до щелчка хост держал 0,9875 и всё ещё держит.
        live.park(slot, -6.0, 0.90, 0.9875);
        for _ in 0..40 {
            live.sync(slot, 0.9875);
            assert_eq!(live.plain(slot), Some(-6.0), "парковка обязана пережить молчание");
        }
    }

    #[test]
    fn a_parked_value_is_released_once_the_host_confirms_it() {
        let live = LiveEdits::new();
        let slot = Slot::Target.index();
        live.park(slot, -6.0, 0.90, 0.9875);

        // Хост сообщает ровно то, что мы послали: значение теперь в самом параметре, накладке больше
        // делать нечего, и она уходит.
        live.sync(slot, 0.90);
        assert_eq!(live.plain(slot), None);
    }

    #[test]
    fn a_parked_value_dies_when_the_host_moves_the_parameter_itself() {
        let live = LiveEdits::new();
        let slot = Slot::Target.index();
        live.park(slot, -6.0, 0.90, 0.9875);

        // Не посланное и не то, что было до правки: автоматизация, отмена, ручка в хостовском микшере.
        // Дальше главным становится хост.
        live.sync(slot, 0.40);
        assert_eq!(live.plain(slot), None);
    }

    /// Та же история, что в журнале Cubase, от начала до конца: молчание, потом эхо, потом — если
    /// хост передумал после подтверждения — снова побеждает его значение. Последний шаг и есть то,
    /// как выглядит хостовский перехват, и замазывать его нарочно не будем.
    #[test]
    fn the_three_answers_arrive_in_the_order_a_host_sends_them() {
        let live = LiveEdits::new();
        let slot = Slot::Split.index();
        live.park(slot, 6000.0, 0.90, 0.9875);

        live.sync(slot, 0.9875);
        assert_eq!(live.plain(slot), Some(6000.0));
        live.sync(slot, 0.90);
        assert_eq!(live.plain(slot), None);

        // Новая парковка, а потом хост возвращает старое значение: это перехват.
        live.park(slot, 12000.0, 0.97, 0.90);
        live.sync(slot, 0.9875);
        assert_eq!(live.plain(slot), None);
    }

    /// Перетаскивание паркует новое значение каждый кадр, и каждый раз `before` отсчитывается от того,
    /// что хост держит в этот момент. Если предыдущий кадр хост подтвердил, дальше едем от него, а не
    /// прыгаем назад.
    #[test]
    fn a_drag_rebases_on_the_value_the_host_last_confirmed() {
        let live = LiveEdits::new();
        let slot = Slot::EfMax.index();

        live.park(slot, 10.0, 0.72, 0.70);
        live.sync(slot, 0.70);
        assert_eq!(live.plain(slot), Some(10.0));

        // Хост подтвердил 0,72, значит следующий кадр перетаскивания отсчитывается от 0,72.
        live.sync(slot, 0.72);
        assert_eq!(live.plain(slot), None);
        live.park(slot, 12.0, 0.76, 0.72);
        live.sync(slot, 0.72);
        assert_eq!(live.plain(slot), Some(12.0));
    }

    #[test]
    fn clearing_forgets_every_slot() {
        let live = LiveEdits::new();
        live.park(Slot::Bypass.index(), 1.0, 1.0, 0.0);
        live.park(Slot::Te.index(), 0.1, 0.2, 0.3);
        live.clear();
        assert_eq!(live.plain(Slot::Bypass.index()), None);
        assert_eq!(live.plain(Slot::Te.index()), None);
    }
}
