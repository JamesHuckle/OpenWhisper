//! One line of the app's debug log, with the part of the app it came from.
//! The app (`start_log` in src-tauri/src/lib.rs) sends each line, through
//! Tauri's log plugin, to stderr, for development, and to `openwhisper.log`
//! in the app's log folder: release builds on Windows have no console, so
//! the file is the only place a user's problem can be read back from.
//!
//! The file gets only what stderr gets: never dictated text, keys or prompts.

/// The log target of every app line; the app's logger writes only this one.
pub const LOG_TARGET: &str = "openwhisper";

/// For `log_line!`: the app crate does not depend on `log` itself.
#[doc(hidden)]
pub use log;

/// Writes `[source] message`; the message takes what `format!` takes and is
/// put together only when the line is written.
#[macro_export]
macro_rules! log_line {
    ($source:literal, $($message:tt)+) => {
        $crate::debug_log::log::info!(
            target: $crate::debug_log::LOG_TARGET,
            "[{}] {}",
            $source,
            format_args!($($message)+)
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

    struct KeepLines;

    impl log::Log for KeepLines {
        fn enabled(&self, _: &log::Metadata) -> bool {
            true
        }
        fn log(&self, record: &log::Record) {
            LINES.lock().unwrap().push(format!(
                "{} {} {}",
                record.target(),
                record.level(),
                record.args()
            ));
        }
        fn flush(&self) {}
    }

    #[test]
    fn log_line_is_an_info_line_of_the_app_target() {
        log::set_logger(&KeepLines).unwrap();
        log::set_max_level(log::LevelFilter::Off);
        let mut built = false;
        crate::log_line!("test", "switched off {}", {
            built = true;
            1
        });
        assert!(!built, "a line that is not written is not put together");

        log::set_max_level(log::LevelFilter::Info);
        let place = "logger";
        crate::log_line!("test", "reaches the logger");
        crate::log_line!("test", "reaches the {place} {} times", 2);
        let lines = LINES.lock().unwrap();
        for line in [
            "openwhisper INFO [test] reaches the logger",
            "openwhisper INFO [test] reaches the logger 2 times",
        ] {
            assert!(lines.iter().any(|kept| kept == line), "{line}");
        }
    }
}
