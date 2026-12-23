//! The configuration's plain settings as one table, so the chat screen, the
//! phone and the web page show and change them without the file (step 52). The
//! chains, lanes and profiles have commands of their own.

use serde::Serialize;

use crate::config::{self, Config, RawHandover, Routing, format_duration};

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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Setting {
    /// `<table>.<key>`, as the file has them.
    pub key: &'static str,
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
        ..
    } = config;
    let setting = |key, kind, help, value| Setting {
        key,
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
    vec![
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
    ]
}

/// `config` with the setting `key` at `value`, or at its default for
/// [`DEFAULT`]. The changed file goes through `config::parse`, so a value the
/// file could not hold is refused in the parser's words.
pub fn change(config: &Config, key: &str, value: &str, allow_fake: bool) -> Result<Config, String> {
    let setting = all(config)
        .into_iter()
        .find(|setting| setting.key == key)
        .ok_or_else(|| format!("no setting named {key}; /settings lists them"))?;
    let (table, name) = key.split_once('.').unwrap_or((key, ""));
    let mut file: toml::Table = config::to_toml(config)
        .parse()
        .map_err(|error: toml::de::Error| error.to_string())?;
    let table = file
        .entry(table)
        .or_insert_with(|| toml::Table::new().into())
        .as_table_mut()
        .ok_or_else(|| format!("{key} is not in a table"))?;
    match value.trim() {
        DEFAULT => {
            table.remove(name);
        }
        value => {
            table.insert(name.to_string(), typed(&setting, value)?);
        }
    }
    config::parse(&file.to_string(), allow_fake).map_err(|error| error.to_string())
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
    };
    typed.ok_or_else(|| format!("{} takes {wants}, or {DEFAULT}", setting.key))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(extra: &str) -> Config {
        let text = format!(
            "{extra}\n[roles]\nplanner = [\"a\"]\nreviewer = [\"a\"]\nworker = [\"a\"]\n\
             [lanes.a]\nharness = \"claude\"\nmodel = \"opus\"\n"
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
            let other = match (setting.kind, setting.key) {
                (Kind::Switch, _) if setting.value == "on" => "off",
                (Kind::Switch, _) => "on",
                (Kind::Choice, _) => setting.choices[1],
                (Kind::Whole, _) => "17",
                (Kind::Decimal, _) => "0.5",
                (Kind::Text, "run.kibitzer") => "a",
                (Kind::Text, _) => "9m",
            };
            let changed = change(&base, setting.key, other, false).unwrap();
            assert_eq!(value(&changed, setting.key), other, "{}", setting.key);
            assert_ne!(changed, base, "{}", setting.key);
            let read = config::parse(&config::to_toml(&changed), false).unwrap();
            assert_eq!(read, changed, "{}", setting.key);
            let back = change(&changed, setting.key, DEFAULT, false).unwrap();
            assert_eq!(value(&back, setting.key), setting.value, "{}", setting.key);
        }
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
        ] {
            let error = change(&base, key, value, false).unwrap_err();
            assert!(error.contains(reason), "{key} = {value}: {error}");
        }
    }
}
