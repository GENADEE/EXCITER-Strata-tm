//! Временная диагностика жестов параметра в живом хосте (перенесена из ветки MB-Limiter, 12.11.2026).
//!
//! Половина истории — наша: что редактор послал и почему слетела припаркованная величина (`live`).
//! Вторая половина — слова хоста: `[vst3] setParameter …` и `[vst3] in_param_changes …`; их пишет
//! продаваемая копия nih-plug (`vendor\nih-plug\src\wrapper\vst3\wrapper.rs::excstrata_host_log`).
//! Обе половины идут в один файл, чтобы таймстампы совпадали и один жест читался как одна история.
//!
//! Файл: `%TEMP%\exciter-strata-gui.log`. В ветке MB-Limiter он назывался `mb-limiter-gui.log`; имя
//! изменено и в копии плагина, и в копии nih-plug, иначе два наших плагина пишут в один журнал.
//!
//! Модуль временный: удалить вместе с вызовами, когда жесты в Cubase разобраны. `on()` — выключатель.

/// Выключатель. `false` оставляет от вызовов ветку, в которую никто не заходит. В тестах всегда
/// `false`, чтобы прогон `cargo test` не писал в журнал живого Cubase.
#[cfg(test)]
pub fn on() -> bool {
    false
}

#[cfg(not(test))]
pub fn on() -> bool {
    true
}

/// Одна строка. Вызывается из потока GUI на каждый жест и из аудио-потока только когда слетает
/// припаркованная величина, то есть аудио-платит за это не чаще раза на жест.
pub fn note(msg: &str) {
    use std::io::Write as _;

    let Some(dir) = std::env::var_os("TEMP") else {
        return;
    };
    let path = std::path::PathBuf::from(dir).join("exciter-strata-gui.log");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let _ = writeln!(file, "{ms} {msg}");
    }
}
