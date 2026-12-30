//! Calls OpenProof's engine from Kotlin (`NativeProofreader`).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use jni::JNIEnv;
use jni::objects::{JClass, JString};
use jni::sys::jstring;
use openproof_core::config::{Config, Paths};
use openproof_core::llm::RemoteLlm;
use openproof_core::usage::Meter;
use openproof_core::{CheckRequest, Engine};
use serde_json::{Value, json};

struct Open {
    home: String,
    key: String,
    engine: Arc<Engine>,
}

/// Kept between checks, so a sentence already checked is not paid for again.
static OPEN: Mutex<Option<Open>> = Mutex::new(None);

fn engine(home: &str, key: &str) -> Arc<Engine> {
    let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(open) = open.as_ref().filter(|o| o.home == home && o.key == key) {
        return open.engine.clone();
    }
    let _ = std::fs::create_dir_all(home);
    let config = Config::default();
    let paths = Paths { root: PathBuf::from(home) };
    let llm = RemoteLlm::new(&config.llm.endpoint, &config.llm.remote_model, Some(key.to_string()), &config.llm.reasoning_effort)
        .with_meter(Meter::new(paths.usage(), config.llm.prices()));
    let engine = Arc::new(Engine::with_llm(config, paths, Some(Arc::new(llm))));
    *open = Some(Open { home: home.into(), key: key.into(), engine: engine.clone() });
    engine
}

/// The desktop app name whose writing style and on/off rule an Android app shares.
fn desktop_app(package: &str) -> &str {
    match package.to_lowercase().as_str() {
        "com.slack" => "slack",
        "com.whatsapp" | "com.whatsapp.w4b" => "whatsapp.root",
        "com.google.android.gm" | "com.microsoft.office.outlook" => "outlook",
        "com.x8bit.bitwarden" => "bitwarden",
        "com.onepassword.android" | "com.agilebits.onepassword" => "1password",
        "keepass2android.keepass2android" | "com.kunzisoft.keepass.free" | "com.kunzisoft.keepass.libre" => "keepass",
        "com.termux" => "cmd",
        _ => package,
    }
}

/// Word fixes for the finished sentences in `text`; with `known_only`, just those already in the
/// cache. Offsets are UTF-16, like Kotlin's.
fn check(engine: &Engine, text: &str, package: &str, known_only: bool) -> Value {
    let app = desktop_app(package);
    if engine.config().profile_for(app, "").is_some_and(|p| p.disabled) {
        return json!({ "fixes": [], "error": null });
    }
    let result = engine.check(&CheckRequest {
        text: text.into(),
        app: app.into(),
        only_complete: true,
        clarity: false,
        model_budget: known_only.then_some(0),
        ..Default::default()
    });
    let fixes: Vec<Value> = result
        .suggestions
        .iter()
        .filter_map(|s| {
            let replacement = s.replacements.first()?;
            Some(json!({
                "id": s.id, "start": s.start_utf16, "end": s.end_utf16,
                "original": s.original, "replacement": replacement, "message": s.message,
            }))
        })
        .collect();
    json!({ "fixes": fixes, "error": result.model_error })
}

/// `request` holds "home" and "key", and either "text" with its "package", or the id to "ignore".
fn run(request: &str) -> Value {
    let request: Value = serde_json::from_str(request).unwrap_or_default();
    let field = |name: &str| request[name].as_str().unwrap_or_default();
    let engine = engine(field("home"), field("key"));
    match request["ignore"].as_str() {
        Some(id) => json!({ "fixes": [], "error": engine.ignore(id).err() }),
        None => check(&engine, field("text"), field("package"), request["known_only"] == true),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_openwhisper_android_proofread_NativeProofreader_nativeRun(mut env: JNIEnv, _class: JClass, request: JString) -> jstring {
    let request: String = env.get_string(&request).map(Into::into).unwrap_or_default();
    // A panic must not cross into Java.
    let answer = catch_unwind(AssertUnwindSafe(|| run(&request)))
        .unwrap_or_else(|_| json!({ "fixes": [], "error": "the proofreader stopped unexpectedly" }));
    env.new_string(answer.to_string()).map_or(std::ptr::null_mut(), |s| s.into_raw())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(name: &str) -> String {
        std::env::temp_dir().join(format!("openwhisper-proofreader-{name}-{}", std::process::id())).display().to_string()
    }

    #[test]
    fn password_managers_and_terminals_are_never_checked() {
        for package in ["com.x8bit.bitwarden", "com.onepassword.android", "com.termux"] {
            // A check would fail for want of a real key, and say so.
            assert_eq!(check(&engine(&home("off"), "no-key"), "She go to work. ", package, false), json!({ "fixes": [], "error": null }));
        }
    }

    #[test]
    fn an_unfinished_sentence_is_not_sent() {
        assert_eq!(check(&engine(&home("open"), "no-key"), "She go to", "com.example", false), json!({ "fixes": [], "error": null }));
    }

    /// Spends a fraction of a cent: `GEMINI_API_KEY=... cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn a_real_mistake_comes_back_with_utf16_offsets() {
        let key = std::env::var("GEMINI_API_KEY").unwrap();
        let home = home("live");
        let text = "🙂 She go to work every day.";
        let engine = engine(&home, &key);
        assert_eq!(check(&engine, text, "com.example", true)["fixes"], json!([]), "nothing is known yet");
        let result = check(&engine, text, "com.example", false);
        assert_eq!(check(&engine, text, "com.example", true), result, "now it is known");
        println!("{result}\n{}", std::fs::read_to_string(format!("{home}/usage.csv")).unwrap());
        let fix = &result["fixes"][0];
        let units: Vec<u16> = text.encode_utf16().collect();
        let range = fix["start"].as_u64().unwrap() as usize..fix["end"].as_u64().unwrap() as usize;
        assert_eq!(String::from_utf16(&units[range]).unwrap(), fix["original"]);
        assert!(fix["replacement"].as_str().unwrap().contains("goes"));
    }
}
