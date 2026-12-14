// Settings > Providers > Usage > Deck AI features: the model each feature runs on, kept in ~/.frugal-deck/settings.json as
// {"aiModels": {"summaries": "local", ...}, "aiFallback": true}. Every feature asks `choice`, so a later local model (Ollama,
// LM Studio) is one more `Model` variant and one more accepted value here; the callers match on `Model` and do not change.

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
}

impl Model {
    fn id(&self) -> &'static str { match self { Model::Local => "local", Model::Claude(alias) => alias } }
    fn parse(feature: Feature, value: &str) -> Option<Model> {
        if value == "local" { return feature.has_local().then_some(Model::Local); }
        CLAUDE.iter().find(|alias| **alias == value).map(|alias| Model::Claude(alias))
    }
    // The alias to pass to `claude --model`, or None when the feature runs without a model.
    pub fn claude(&self) -> Option<&'static str> { if let Model::Claude(alias) = self { Some(alias) } else { None } }
}

// The stored choice, or the feature's default when it is missing, unknown or not allowed for that feature.
pub fn choice(settings: &Value, feature: Feature) -> Model {
    settings["aiModels"][feature.key()].as_str().and_then(|value| Model::parse(feature, value)).unwrap_or_else(|| feature.default())
}

// On unless turned off.
pub fn fallback_on(settings: &Value) -> bool { settings["aiFallback"] != false }

// The model for the one retry after `chosen` failed: Haiku, unless the fallback is off or Haiku already failed.
pub fn retry_model(chosen: &str, fallback: bool) -> Option<&'static str> { (fallback && chosen != FALLBACK_MODEL).then_some(FALLBACK_MODEL) }

// What a call runs on: the chosen Claude alias, whether a failure retries with Haiku, and the debug log area.
pub struct Pick {
    pub alias: &'static str,
    fallback: bool,
    area: &'static str,
}

// None when the feature is set to run without a model.
pub fn pick(app: &AppHandle, feature: Feature) -> Option<Pick> {
    let settings = app.state::<Mutex<Accounts>>().lock().unwrap().load();
    Some(Pick { alias: choice(&settings, feature).claude()?, fallback: fallback_on(&settings), area: feature.key() })
}

impl Pick {
    // Runs `call` with the chosen model; when it fails and the fallback applies, once more with Haiku. `retryable` tells a failure
    // of the model from one the model did not cause.
    pub fn run<T, E: std::fmt::Display>(&self, retryable: impl Fn(&E) -> bool, mut call: impl FnMut(&str) -> Result<T, E>) -> Result<T, E> {
        match call(self.alias) {
            Err(error) if retryable(&error) => match retry_model(self.alias, self.fallback) {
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
    let models: serde_json::Map<String, Value> = FEATURES.into_iter().map(|feature| (feature.key().to_owned(), json!(choice(&settings, feature).id()))).collect();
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
        let run = |alias, fallback, retryable: bool| {
            let mut tried = Vec::new();
            let result: Result<&str, String> = Pick { alias, fallback, area: "test" }.run(|_| retryable, |model| { tried.push(model.to_owned()); if model == "haiku" && alias != "haiku" { Ok("done") } else { Err("failed".into()) } });
            (tried, result.is_ok())
        };
        assert_eq!(run("sonnet", true, true), (vec!["sonnet".to_owned(), "haiku".to_owned()], true));
        assert_eq!(run("sonnet", false, true), (vec!["sonnet".to_owned()], false));
        assert_eq!(run("sonnet", true, false), (vec!["sonnet".to_owned()], false));
        assert_eq!(run("haiku", true, true), (vec!["haiku".to_owned()], false));
    }
}
