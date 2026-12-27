//! The configuration's plain settings as one table, so the chat screen, the
//! phone and the web page show and change them without the file (step 52). A
//! lane's settings follow as `lanes.<lane>.<key>`; its harness and model, the
//! chains and the profiles have commands of their own.

use serde::Serialize;

use crate::config::{
    self, Budget, Config, ConfigError, Lane, Price, RawHandover, Routing, format_duration,
};

/// The word that takes a key out of the file, back to its default.
pub const DEFAULT: &str = "default";
const SWITCH: &[&str] = &["on", "off"];

/// What a value looks like, for the parser and for the page's form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Switch,
    Choice,
    Whole,
    Decimal,
    Text,
    /// `<name>=<value>` words, kept as an inline table.
    Pairs,
    /// Words; a quote keeps one with spaces together.
    Words,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Setting {
    /// `<table>.<key>`, as the file has them.
    pub key: String,
    pub kind: Kind,
    /// The words a switch or a choice takes.
    pub choices: &'static [&'static str],
    pub help: &'static str,
    /// The value now, written as `change` reads it; empty when unset.
    pub value: String,
}

/// Every setting with the value `config` has.
pub fn all(config: &Config) -> Vec<Setting> {
    let Config {
        run,
        lead,
        policy,
        ui,
        memory,
        worktree,
        raw,
        lanes,
        ..
    } = config;
    let setting = |key: &str, kind, help, value| Setting {
        key: key.to_string(),
        kind,
        choices: if kind == Kind::Switch { SWITCH } else { &[] },
        help,
        value,
    };
    let switch = |key, help, on: bool| {
        setting(
            key,
            Kind::Switch,
            help,
            if on { "on" } else { "off" }.into(),
        )
    };
    let whole = |key, help, value: String| setting(key, Kind::Whole, help, value);
    let text = |key, help, value: Option<&String>| {
        setting(key, Kind::Text, help, value.cloned().unwrap_or_default())
    };
    let time = |key, help, value| setting(key, Kind::Text, help, format_duration(value));
    let choice = |key, help, choices, value: &str| Setting {
        choices,
        ..setting(key, Kind::Choice, help, value.to_string())
    };
    let mut settings = vec![
        choice(
            "run.mode",
            "a lead that delegates, or planner, worker and reviewer",
            &["lead", "pipeline"],
            run.mode.name(),
        ),
        switch(
            "lead.yolo",
            "let the lead run any command, merge and push included",
            lead.yolo,
        ),
        text(
            "run.check",
            "command run after each worker attempt, before the review",
            run.check.as_ref(),
        ),
        whole(
            "run.max_attempts",
            "attempts per task, 1 to 20",
            run.max_attempts.to_string(),
        ),
        time(
            "run.idle_timeout",
            "stop a job that prints nothing for this long, like 5m",
            run.idle_timeout,
        ),
        time(
            "run.job_timeout",
            "stop a job after this long, like 30m",
            run.job_timeout,
        ),
        setting(
            "run.max_cost_usd",
            Kind::Decimal,
            "pause a run before it spends more than this, in dollars",
            run.max_cost_usd
                .map(|usd| usd.to_string())
                .unwrap_or_default(),
        ),
        switch(
            "run.resume_sessions",
            "continue the worker's own session after a review",
            run.resume_sessions,
        ),
        switch(
            "run.review_other_model",
            "review a delegated task on another model than the worker's",
            run.review_other_model,
        ),
        text(
            "run.kibitzer",
            "lane that names a task's traps before the first attempt",
            run.kibitzer.as_ref(),
        ),
        switch(
            "run.worker_push",
            "let workers run git push",
            run.worker_push,
        ),
        switch(
            "run.worktree",
            "give every run a worktree and branch of its own",
            run.worktree,
        ),
        whole(
            "lead.delegations",
            "tasks the lead may delegate per message",
            lead.delegations.to_string(),
        ),
        whole(
            "lead.token_cap",
            "tokens for a lead session and its tasks",
            lead.token_cap
                .map(|cap| cap.to_string())
                .unwrap_or_default(),
        ),
        whole(
            "lead.ask_seconds",
            "seconds a lead's question waits for you, 10 to 900",
            lead.ask_seconds.to_string(),
        ),
        time(
            "lead.turn_timeout",
            "stop a lead turn after this long, like 2h",
            lead.turn_timeout,
        ),
        setting(
            "policy.min_remaining",
            Kind::Decimal,
            "skip a lane with less quota left than this, 0 to 1",
            policy.min_remaining.to_string(),
        ),
        choice(
            "policy.routing",
            "how the next worker lane is chosen",
            &["order", "smart", "pace"],
            Routing::name(policy.routing),
        ),
        switch(
            "memory.read",
            "give the planner the project memory",
            memory.read,
        ),
        switch(
            "memory.record_runs",
            "add an entry to the memory when a run is done",
            memory.record_runs,
        ),
        switch(
            "memory.worker_read",
            "give workers the project memory",
            memory.worker_read,
        ),
        text(
            "worktree.on_create",
            "command that prepares a run's new worktree",
            worktree.on_create.as_ref(),
        ),
        text(
            "worktree.on_finish",
            "command that cleans up after a run in a worktree",
            worktree.on_finish.as_ref(),
        ),
        choice(
            "raw.handover",
            "who writes the hand-over for /raw",
            &["onerig", "copass"],
            match raw.handover {
                RawHandover::Onerig => "onerig",
                RawHandover::Copass => "copass",
            },
        ),
        switch("ui.mouse", "use the mouse on the screen", ui.mouse),
    ];
    settings.extend(lanes.iter().flat_map(|(name, lane)| of_lane(name, lane)));
    settings
}

/// The settings of the lane `name` that its harness takes.
fn of_lane(name: &str, lane: &Lane) -> Vec<Setting> {
    let text = |value: &Option<String>| value.clone().unwrap_or_default();
    [
        (
            "budget",
            Kind::Pairs,
            "limit for a day, week or month: usd=5 per=day, or tokens=2000000 per=week",
            lane.budget.map(budget_text).unwrap_or_default(),
        ),
        (
            "price",
            Kind::Pairs,
            "dollars per million tokens: input=0.3 output=1.2 cache_read=0.03",
            lane.price.map(price_text).unwrap_or_default(),
        ),
        (
            "idle_timeout",
            Kind::Text,
            "stop its job when it prints nothing for this long, like 10m",
            lane.idle_timeout.map(format_duration).unwrap_or_default(),
        ),
        (
            "account",
            Kind::Text,
            "login of its own, named as in onerig login",
            text(&lane.account),
        ),
        (
            "base_url",
            Kind::Text,
            "address of its model gateway",
            text(&lane.base_url),
        ),
        (
            "quota_group",
            Kind::Text,
            "quota it shares with other models",
            text(&lane.quota_group),
        ),
        (
            "bin",
            Kind::Text,
            "program to run, a name or a path",
            lane.bin.clone(),
        ),
        (
            "command",
            Kind::Words,
            "program and arguments; the prompt goes to its stdin",
            words_text(&lane.command),
        ),
        (
            "probe",
            Kind::Words,
            "program and arguments that print its version",
            words_text(lane.probe.as_deref().unwrap_or_default()),
        ),
        (
            "quota_signs",
            Kind::Words,
            "texts of a failed job that is out of quota: \"rate limit\" 429",
            words_text(&lane.quota_signs),
        ),
        (
            "auth_signs",
            Kind::Words,
            "texts of a failed job that is not signed in",
            words_text(&lane.auth_signs),
        ),
    ]
    .into_iter()
    .filter(|(key, ..)| config::key_applies(key, lane.harness))
    .map(|(key, kind, help, value)| Setting {
        key: format!("lanes.{name}.{key}"),
        kind,
        choices: &[],
        help,
        value,
    })
    .collect()
}

fn budget_text(budget: Budget) -> String {
    pairs_text(&[
        ("usd", budget.usd.map(|usd| usd.to_string())),
        ("tokens", budget.tokens.map(|tokens| tokens.to_string())),
        ("per", Some(budget.per.name().to_string())),
    ])
}

fn price_text(price: Price) -> String {
    let rate = |rate: Option<f64>| rate.map(|rate| rate.to_string());
    pairs_text(&[
        ("input", rate(price.input)),
        ("output", rate(price.output)),
        ("cache_read", rate(price.cache_read)),
        ("cache_write", rate(price.cache_write)),
    ])
}

fn pairs_text(pairs: &[(&str, Option<String>)]) -> String {
    let given: Vec<String> = pairs
        .iter()
        .filter_map(|(name, value)| Some(format!("{name}={}", value.as_ref()?)))
        .collect();
    given.join(" ")
}

/// The inline table of `usd=5 per=day`.
fn pairs(text: &str) -> Option<toml::Value> {
    let table: Option<toml::Table> = text
        .split_whitespace()
        .map(|word| {
            let (name, value) = word.split_once('=')?;
            let whole = value.parse::<i64>().ok().map(toml::Value::from);
            let number = || value.parse::<f64>().ok().map(toml::Value::from);
            let value = whole.or_else(number).unwrap_or_else(|| value.into());
            Some((name.to_string(), value))
        })
        .collect();
    table.map(Into::into)
}

/// `words` as [`words`] reads them back.
fn words_text(words: &[String]) -> String {
    let quoted: Vec<String> = words
        .iter()
        .map(|word| match word {
            word if word.contains('"') => format!("'{word}'"),
            word if word.is_empty() || word.contains(|c: char| c.is_whitespace() || c == '\'') => {
                format!("\"{word}\"")
            }
            word => word.clone(),
        })
        .collect();
    quoted.join(" ")
}

/// The words of `text`; `None` when a quote is not closed. A phone's curly
/// quotes count as straight ones, and a backslash is a plain character, so a
/// Windows path keeps its own.
fn words(text: &str) -> Option<toml::Value> {
    let mut words: Vec<String> = Vec::new();
    let mut word: Option<String> = None;
    let mut open: Option<char> = None;
    for character in text.chars() {
        let mark = match character {
            '“' | '”' => '"',
            other => other,
        };
        match open {
            Some(quote) if quote == mark => open = None,
            None if mark == '"' || mark == '\'' => {
                open = Some(mark);
                word.get_or_insert_default();
            }
            None if mark.is_whitespace() => words.extend(word.take()),
            _ => word.get_or_insert_default().push(character),
        }
    }
    words.extend(word);
    open.is_none().then(|| words.into())
}

/// `config` with the setting `key` at `value`, or at its default for
/// [`DEFAULT`]. The changed file goes through `config::parse`, so a value the
/// file could not hold is refused in the parser's words.
pub fn change(config: &Config, key: &str, value: &str, allow_fake: bool) -> Result<Config, String> {
    let setting = all(config)
        .into_iter()
        .find(|setting| setting.key == key)
        .ok_or_else(|| format!("no setting named {key}; /settings lists them"))?;
    let (path, name) = key.rsplit_once('.').unwrap_or((key, ""));
    let mut file: toml::Table = config::to_toml(config)
        .parse()
        .map_err(|error: toml::de::Error| error.to_string())?;
    let table = path
        .split('.')
        .try_fold(&mut file, |table, part| {
            let inner = table
                .entry(part)
                .or_insert_with(|| toml::Table::new().into());
            inner.as_table_mut()
        })
        .ok_or_else(|| format!("{key} is not in a table"))?;
    match value.trim() {
        DEFAULT => {
            table.remove(name);
        }
        value => {
            table.insert(name.to_string(), typed(&setting, value)?);
        }
    }
    config::parse(&file.to_string(), allow_fake).map_err(|error| refusal(key, error))
}

fn refusal(key: &str, error: ConfigError) -> String {
    match error {
        // The line numbers above the reason are of a text the owner never sees.
        ConfigError::Syntax(text) => {
            let reason = text.trim_end().lines().last().unwrap_or_default();
            format!("{key}: {reason}")
        }
        error => error.to_string(),
    }
}

fn typed(setting: &Setting, value: &str) -> Result<toml::Value, String> {
    let listed = setting.choices.contains(&value);
    let (typed, wants) = match setting.kind {
        Kind::Switch => (listed.then(|| (value == "on").into()), "on or off".into()),
        Kind::Choice => (listed.then(|| value.into()), setting.choices.join(", ")),
        Kind::Whole => (
            value.parse::<i64>().ok().map(Into::into),
            "a whole number".into(),
        ),
        Kind::Decimal => (value.parse::<f64>().ok().map(Into::into), "a number".into()),
        Kind::Text => (Some(value.into()), String::new()),
        Kind::Pairs => (pairs(value), "words like name=value".into()),
        Kind::Words => (words(value), "words with every quote closed".into()),
    };
    typed.ok_or_else(|| format!("{} takes {wants}, or {DEFAULT}", setting.key))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(extra: &str) -> Config {
        let text = format!(
            "{extra}\n[roles]\nplanner = [\"a\"]\nreviewer = [\"a\"]\nworker = [\"a\"]\n\
             [lanes.a]\nharness = \"claude\"\nmodel = \"opus\"\n\
             [lanes.g]\nharness = \"agy\"\nmodel = \"gemini\"\n\
             [lanes.own]\nharness = \"command\"\ncommand = [\"llm\"]\n"
        );
        config::parse(&text, false).unwrap()
    }

    fn value(config: &Config, key: &str) -> String {
        let settings = all(config);
        settings.into_iter().find(|s| s.key == key).unwrap().value
    }

    /// Each setting takes another value, shows it, survives the file, and
    /// goes back to its default.
    #[test]
    fn every_setting_changes_shows_and_goes_back_to_its_default() {
        let base = config("");
        for setting in all(&base) {
            let key = setting.key.as_str();
            let last = key.rsplit('.').next().unwrap();
            let other = match (setting.kind, last) {
                (Kind::Switch, _) if setting.value == "on" => "off",
                (Kind::Switch, _) => "on",
                (Kind::Choice, _) => setting.choices[1],
                (Kind::Whole, _) => "17",
                (Kind::Decimal, _) => "0.5",
                (Kind::Text, "kibitzer") => "a",
                (Kind::Text, "base_url") => "http://127.0.0.1:4000",
                (Kind::Text, _) => "9m",
                (Kind::Pairs, "budget") => "usd=0.5 per=week",
                (Kind::Pairs, _) => "input=0.3 cache_read=0.03",
                (Kind::Words, _) => r#"c:\bin\llm.exe "rate limit" '{"a":1}' "it's""#,
            };
            let changed = change(&base, key, other, false).unwrap();
            assert_eq!(value(&changed, key), other, "{key}");
            assert_ne!(changed, base, "{key}");
            let read = config::parse(&config::to_toml(&changed), false).unwrap();
            assert_eq!(read, changed, "{key}");
            match change(&changed, key, DEFAULT, false) {
                Ok(back) => assert_eq!(value(&back, key), setting.value, "{key}"),
                Err(error) => {
                    assert_eq!(key, "lanes.own.command", "{error}");
                    assert!(error.contains("is required for a command lane"), "{error}");
                }
            }
        }
    }

    #[test]
    fn a_lane_lists_the_keys_its_harness_takes() {
        let listed = all(&config(""));
        let keys = |lane: &str| -> Vec<&str> {
            let prefix = format!("lanes.{lane}.");
            let of_lane = listed.iter().filter_map(|s| s.key.strip_prefix(&prefix));
            of_lane.collect()
        };
        assert_eq!(
            keys("a"),
            [
                "budget",
                "price",
                "idle_timeout",
                "account",
                "base_url",
                "bin"
            ]
        );
        assert_eq!(
            keys("g"),
            ["budget", "price", "idle_timeout", "quota_group", "bin"]
        );
        assert_eq!(
            keys("own"),
            [
                "price",
                "idle_timeout",
                "command",
                "probe",
                "quota_signs",
                "auth_signs"
            ]
        );
    }

    #[test]
    fn a_budget_and_a_phones_curly_quotes_are_read() {
        let base = config("");
        let changed = change(&base, "lanes.a.budget", "tokens=2000000 per=day", false).unwrap();
        assert_eq!(
            changed.lanes["a"].budget,
            Some(Budget {
                usd: None,
                tokens: Some(2_000_000),
                per: config::Period::Day,
            })
        );
        let changed = change(&base, "lanes.own.quota_signs", "“rate limit” 429", false).unwrap();
        assert_eq!(changed.lanes["own"].quota_signs, ["rate limit", "429"]);
    }

    #[test]
    fn a_change_leaves_the_other_settings_and_the_lanes_alone() {
        let base = config("[run]\ncheck = \"make test\"\n[lead]\nyolo = false\n");
        let changed = change(&base, "run.max_attempts", " 3 ", false).unwrap();
        let mut expected = base.clone();
        expected.run.max_attempts = 3;
        assert_eq!(changed, expected);
    }

    #[test]
    fn a_value_the_file_could_not_hold_is_refused_with_the_reason() {
        let base = config("");
        for (key, value, reason) in [
            ("run.nope", "1", "no setting named run.nope"),
            ("roles.worker", "a", "no setting named roles.worker"),
            ("run.max_attempts", "many", "takes a whole number"),
            ("run.max_attempts", "21", "from 1 to 20"),
            ("run.max_cost_usd", "free", "takes a number"),
            ("run.max_cost_usd", "inf", "run.max_cost_usd"),
            ("policy.min_remaining", "nan", "from 0 to 1"),
            ("run.worktree", "yes", "takes on or off"),
            ("policy.routing", "random", "takes order, smart, pace"),
            ("run.idle_timeout", "soon", "run.idle_timeout"),
            ("run.kibitzer", "nobody", "kibitzer"),
            ("lanes.b.bin", "claude", "no setting named lanes.b.bin"),
            ("lanes.a.model", "opus", "no setting named lanes.a.model"),
            ("lanes.a.budget", "5", "takes words like name=value"),
            ("lanes.a.budget", "usd=5", "missing field `per`"),
            ("lanes.a.budget", "usd=5 per=year", "unknown variant `year`"),
            ("lanes.a.budget", "usd=0 per=day", "one limit above zero"),
            ("lanes.a.price", "in=1", "unknown field `in`"),
            ("lanes.a.idle_timeout", "soon", "lanes.a.idle_timeout"),
            ("lanes.own.command", "'llm -m", "every quote closed"),
            ("lanes.own.quota_signs", "\"\"", "an empty sign"),
        ] {
            let error = change(&base, key, value, false).unwrap_err();
            assert!(error.contains(reason), "{key} = {value}: {error}");
            assert!(!error.contains('\n'), "{key} = {value}: {error}");
        }
    }
}
