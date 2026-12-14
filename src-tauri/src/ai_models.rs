// Settings > Providers > Usage > Deck AI features: the model each feature runs on, kept in ~/.frugal-deck/settings.json as
// {"aiModels": {"summaries": "local", ...}, "aiFallback": true}. Every feature asks `choice`. A detected model on Ollama or LM Studio
// (local_models.rs) is stored as its ref, "ollama@192.168.1.40:11434/qwen3:8b"; `ask_claude` sends those to the server.

use crate::accounts::{object, Accounts};
use serde_json::{json, Value};
use std::sync::Mutex;
use tauri::{AppHandle, Manager, State};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Feature {
    Summaries,
    Titles,
    Ask,
    Mcp,
}

pub const FEATURES: [Feature; 4] = [Feature::Summaries, Feature::Titles, Feature::Ask, Feature::Mcp];
// The aliases `claude --model` takes; organizer.rs validates the same three.
const CLAUDE: [&str; 3] = ["haiku", "sonnet", "opus"];
pub const FALLBACK_MODEL: &str = "haiku";

impl Feature {
    pub fn key(self) -> &'static str {
        match self { Feature::Summaries => "summaries", Feature::Titles => "titles", Feature::Ask => "ask", Feature::Mcp => "mcp" }
    }
    fn from_key(key: &str) -> Option<Feature> { FEATURES.into_iter().find(|feature| feature.key() == key) }
    // What each feature ran on before this setting existed. Summaries stay local until AI is chosen.
    fn default(self) -> Model {
        match self { Feature::Summaries => Model::Local, Feature::Titles => Model::Claude("sonnet"), Feature::Ask | Feature::Mcp => Model::Claude("haiku") }
    }
    // Summaries have the local first-sentence path and MCP has the registry and known-server lookup; titles and Ask AI need a model.
    fn has_local(self) -> bool { matches!(self, Feature::Summaries | Feature::Mcp) }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Model {
    // No model: the feature's own non-AI path.
    Local,
    // A Claude alias on the primary account.
    Claude(&'static str),
    // A model on Ollama or LM Studio, by its ref.
    Server(String),
}

impl Model {
    fn id(&self) -> String { match self { Model::Local => "local".into(), Model::Claude(alias) => (*alias).into(), Model::Server(reference) => reference.clone() } }
    fn parse(feature: Feature, value: &str) -> Option<Model> {
        if value == "local" { return feature.has_local().then_some(Model::Local); }
        CLAUDE.iter().find(|alias| **alias == value).map(|alias| Model::Claude(alias)).or_else(|| crate::local_models::parse_ref(value).map(|_| Model::Server(value.to_owned())))
    }
    // The alias to pass to `claude --model`, or None when the feature runs without a model.
    pub fn claude(&self) -> Option<&'static str> { if let Model::Claude(alias) = self { Some(alias) } else { None } }
}

// The stored choice, or the feature's default when it is missing, unknown or not allowed for that feature.
pub fn choice(settings: &Value, feature: Feature) -> Model {
    settings["aiModels"][feature.key()].as_str().and_then(|value| Model::parse(feature, value)).unwrap_or_else(|| feature.default())
}

// `choice`, except that a local model no scan offers any more (removed, turned off, or not listed by its server) is the feature's default.
// `offered` is what the last scan found, or None before any scan.
pub fn choice_among(settings: &Value, feature: Feature, offered: Option<&[String]>) -> Model {
    match choice(settings, feature) {
        Model::Server(reference) if offered.is_some_and(|offered| !offered.contains(&reference)) => feature.default(),
        model => model,
    }
}

// On unless turned off.
pub fn fallback_on(settings: &Value) -> bool { settings["aiFallback"] != false }

// The model for the one retry after `chosen` failed: Haiku, unless the fallback is off or Haiku already failed.
pub fn retry_model(chosen: &str, fallback: bool) -> Option<&'static str> { (fallback && chosen != FALLBACK_MODEL).then_some(FALLBACK_MODEL) }

// What a call runs on: the chosen Claude alias, whether a failure retries with Haiku, and the debug log area.
pub struct Pick {
    // The Claude alias, or the ref of a local model.
    pub alias: String,
    fallback: bool,
    area: &'static str,
}

// None when the feature is set to run without a model. A local model that is gone (its server answers without it, or it was removed or
// turned off) is the feature's default; one whose server does not answer stays, and the call fails into the fallback.
pub fn pick(app: &AppHandle, feature: Feature) -> Option<Pick> {
    let settings = app.state::<Mutex<Accounts>>().lock().unwrap().load();
    let model = match choice(&settings, feature) {
        Model::Server(reference) if !crate::local_models::parse_ref(&reference).is_some_and(|server| crate::local_models::still_offered(&settings, &server)) => feature.default(),
        model => model,
    };
    let alias = match model { Model::Server(reference) => reference, other => other.claude()?.to_owned() };
    Some(Pick { alias, fallback: fallback_on(&settings), area: feature.key() })
}

impl Pick {
    // The alias to put in the organizer's options, which only take Claude's: a local model's call reads its own ref instead.
    pub fn claude_alias(&self) -> &str { if CLAUDE.contains(&self.alias.as_str()) { &self.alias } else { FALLBACK_MODEL } }

    // Runs `call` with the chosen model; when it fails and the fallback applies, once more with Haiku. `retryable` tells a failure
    // of the model from one the model did not cause.
    pub fn run<T, E: std::fmt::Display>(&self, retryable: impl Fn(&E) -> bool, mut call: impl FnMut(&str) -> Result<T, E>) -> Result<T, E> {
        match call(&self.alias) {
            Err(error) if retryable(&error) => match retry_model(&self.alias, self.fallback) {
                Some(retry) => {
                    crate::debug_log!(self.area, "{} failed ({error}); retrying with {retry}", self.alias);
                    call(retry)
                }
                None => Err(error),
            },
            done => done,
        }
    }
}

#[tauri::command]
pub fn ai_models_get(accounts: State<Mutex<Accounts>>) -> Value {
    let settings = accounts.lock().unwrap().load();
    let offered = crate::local_models::last_scan();
    let models: serde_json::Map<String, Value> = FEATURES.into_iter().map(|feature| (feature.key().to_owned(), json!(choice_among(&settings, feature, offered.as_deref()).id()))).collect();
    json!({"models": models, "fallback": fallback_on(&settings)})
}

#[tauri::command]
pub fn ai_models_set(accounts: State<Mutex<Accounts>>, feature: String, model: String) -> Result<(), String> {
    let Some(feature) = Feature::from_key(&feature) else { return Err(crate::i18n::t("error.invalid-request", &[])); };
    let Some(model) = Model::parse(feature, &model) else { return Err(crate::i18n::t("error.invalid-request", &[])); };
    let accounts = accounts.lock().unwrap();
    let mut settings = accounts.load();
    let models = object(&mut settings).entry("aiModels").or_insert_with(|| json!({}));
    object(models).insert(feature.key().to_owned(), json!(model.id()));
    accounts.save(&settings).map_err(|error| error.to_string())
}

#[tauri::command]
pub fn ai_fallback_set(accounts: State<Mutex<Accounts>>, on: Value) -> Result<(), String> {
    let Some(on) = on.as_bool() else { return Ok(()); };
    let accounts = accounts.lock().unwrap();
    let mut settings = accounts.load();
    object(&mut settings).insert("aiFallback".into(), json!(on));
    accounts.save(&settings).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_what_the_features_ran_on_before() {
        let none = json!({});
        assert_eq!(choice(&none, Feature::Summaries), Model::Local);
        assert_eq!(choice(&none, Feature::Titles), Model::Claude("sonnet"));
        assert_eq!(choice(&none, Feature::Ask), Model::Claude("haiku"));
        assert_eq!(choice(&none, Feature::Mcp), Model::Claude("haiku"));
        assert!(fallback_on(&none));
    }

    #[test]
    fn a_stored_choice_wins() {
        let settings = json!({"aiModels": {"summaries": "sonnet", "ask": "opus", "mcp": "local", "titles": "haiku"}});
        assert_eq!(choice(&settings, Feature::Summaries), Model::Claude("sonnet"));
        assert_eq!(choice(&settings, Feature::Ask), Model::Claude("opus"));
        assert_eq!(choice(&settings, Feature::Mcp), Model::Local);
        assert_eq!(choice(&settings, Feature::Titles), Model::Claude("haiku"));
        assert_eq!(Model::Claude("haiku").claude(), Some("haiku"));
        assert_eq!(Model::Local.claude(), None);
    }

    #[test]
    fn an_unknown_stored_value_falls_back_to_the_default() {
        for stored in [json!("gpt-9"), json!("--dangerous"), json!(""), json!(7), json!(null), json!("Haiku")] {
            let settings = json!({"aiModels": {"summaries": stored, "titles": stored, "ask": stored, "mcp": stored}});
            for feature in FEATURES { assert_eq!(choice(&settings, feature), feature.default(), "{stored} for {}", feature.key()); }
        }
        // Local is only for features with a path that needs no model.
        let settings = json!({"aiModels": {"titles": "local", "ask": "local"}});
        assert_eq!(choice(&settings, Feature::Titles), Model::Claude("sonnet"));
        assert_eq!(choice(&settings, Feature::Ask), Model::Claude("haiku"));
        assert_eq!(choice(&json!({"aiModels": "x"}), Feature::Ask), Model::Claude("haiku"));
        assert_eq!(choice(&Value::Null, Feature::Summaries), Model::Local);
    }

    #[test]
    fn the_fallback_retries_once_with_haiku() {
        assert_eq!(retry_model("sonnet", true), Some("haiku"));
        assert_eq!(retry_model("opus", true), Some("haiku"));
        // Haiku failing again would be the same call.
        assert_eq!(retry_model("haiku", true), None);
        assert_eq!(retry_model("sonnet", false), None);
        assert!(!fallback_on(&json!({"aiFallback": false})));
        assert!(fallback_on(&json!({"aiFallback": true})));
        assert!(fallback_on(&json!({"aiFallback": "no"})));
    }

    #[test]
    fn set_values_are_checked_per_feature() {
        assert!(Model::parse(Feature::Summaries, "local").is_some());
        assert!(Model::parse(Feature::Titles, "local").is_none());
        assert!(Model::parse(Feature::Titles, "sonnet").is_some());
        assert!(Model::parse(Feature::Ask, "llama3").is_none());
        assert!(Feature::from_key("mcp") == Some(Feature::Mcp) && Feature::from_key("other").is_none());
    }

    #[test]
    fn a_failed_call_runs_again_with_haiku_only_when_allowed() {
        let run = |alias: &'static str, fallback, retryable: bool| {
            let mut tried = Vec::new();
            let result: Result<&str, String> = Pick { alias: alias.into(), fallback, area: "test" }.run(|_| retryable, |model| { tried.push(model.to_owned()); if model == "haiku" && alias != "haiku" { Ok("done") } else { Err("failed".into()) } });
            (tried, result.is_ok())
        };
        assert_eq!(run("sonnet", true, true), (vec!["sonnet".to_owned(), "haiku".to_owned()], true));
        assert_eq!(run("sonnet", false, true), (vec!["sonnet".to_owned()], false));
        assert_eq!(run("sonnet", true, false), (vec!["sonnet".to_owned()], false));
        assert_eq!(run("haiku", true, true), (vec!["haiku".to_owned()], false));
    }

    const OLLAMA: &str = "ollama@192.168.1.40:11434/qwen3:8b";
    const STUDIO: &str = "lmstudio@127.0.0.1:1234/qwen/qwen3-8b";

    #[test]
    fn a_local_model_can_be_chosen_for_every_feature() {
        for feature in FEATURES {
            let settings = json!({"aiModels": {feature.key(): OLLAMA}});
            assert_eq!(choice(&settings, feature), Model::Server(OLLAMA.into()), "{}", feature.key());
            assert_eq!(Model::parse(feature, STUDIO), Some(Model::Server(STUDIO.into())));
        }
        assert_eq!(Model::Server(OLLAMA.into()).id(), OLLAMA);
        assert_eq!(Model::Server(OLLAMA.into()).claude(), None);
        // Only a well-formed ref is accepted: a server, an address with a port, and a model.
        for bad in ["ollama@192.168.1.40/qwen3", "ollama@192.168.1.40:11434", "ollama@a b:1/m", "other@127.0.0.1:1/m", "ollama@127.0.0.1:11434/", "http://127.0.0.1:11434/m"] {
            assert_eq!(Model::parse(Feature::Ask, bad), None, "{bad}");
            let settings = json!({"aiModels": {"ask": bad}});
            assert_eq!(choice(&settings, Feature::Ask), Feature::Ask.default());
        }
    }

    #[test]
    fn a_stored_local_model_that_is_gone_falls_back_to_the_feature_default() {
        let settings = json!({"aiModels": {"summaries": OLLAMA, "titles": OLLAMA, "ask": STUDIO, "mcp": "haiku"}});
        let offered = [OLLAMA.to_owned()];
        assert_eq!(choice_among(&settings, Feature::Summaries, Some(&offered)), Model::Server(OLLAMA.into()));
        assert_eq!(choice_among(&settings, Feature::Titles, Some(&offered)), Model::Server(OLLAMA.into()));
        // Not offered any more: each feature's own default, including Summaries' local path.
        assert_eq!(choice_among(&settings, Feature::Ask, Some(&offered)), Model::Claude("haiku"));
        assert_eq!(choice_among(&settings, Feature::Summaries, Some(&[])), Model::Local);
        assert_eq!(choice_among(&settings, Feature::Titles, Some(&[])), Model::Claude("sonnet"));
        // Before any scan nothing is known, so the stored choice stays; Claude and local choices never depend on a scan.
        assert_eq!(choice_among(&settings, Feature::Ask, None), Model::Server(STUDIO.into()));
        assert_eq!(choice_among(&settings, Feature::Mcp, Some(&[])), Model::Claude("haiku"));
    }

    #[test]
    fn a_local_pick_retries_with_haiku_and_keeps_the_options_valid() {
        let pick = Pick { alias: OLLAMA.into(), fallback: true, area: "test" };
        assert_eq!(pick.claude_alias(), "haiku");
        assert_eq!(Pick { alias: "opus".into(), fallback: true, area: "test" }.claude_alias(), "opus");
        let mut tried = Vec::new();
        let result: Result<&str, String> = pick.run(|_| true, |model| { tried.push(model.to_owned()); if model == "haiku" { Ok("done") } else { Err("server down".into()) } });
        assert_eq!((tried, result), (vec![OLLAMA.to_owned(), "haiku".to_owned()], Ok("done")));
        let mut tried = 0;
        let result: Result<&str, String> = Pick { alias: OLLAMA.into(), fallback: false, area: "test" }.run(|_| true, |_| { tried += 1; Err("server down".into()) });
        assert_eq!((tried, result), (1, Err("server down".to_owned())));
    }
}
