//! Tools with which every AI talks to the user in more than text: a question, a plan, and its steps.
//!
//! A question ends the turn, and the next message answers it. So nobody has to wait, and a restart loses nothing.
use anyhow::{Context, Result, bail};
use maisbot_protocol::Entry;
use serde_json::{Value, json};

use crate::{Hub, own::OwnTool};

pub const ASK: &str = "ask_user";
pub const PLAN: &str = "propose_plan";
pub const STEPS: &str = "steps";

/// More are hard to choose from.
const OPTIONS: usize = 6;
const OPTION: usize = 200;
const TEXT: usize = 20_000;
const MOST_STEPS: usize = 30;

const END: &str = "The user sees it now. End your turn without writing anything else; the next message is the answer.";

/// What an AI hears that should first make a plan.
pub const PLANNING: &str = "The user wants a plan first. Until the user has agreed, only look around: read files and run commands \
    that change nothing. If something is open that decides about the plan, ask with ask_user. Then show the plan with \
    propose_plan, in the language of the user: what you will change and where, in which order, and how you will check it. Leave \
    out whole programs.";

pub fn tools(planner: bool) -> Vec<OwnTool> {
    let tool = |name, reads, description, required: &[&str], properties: Value| {
        let schema = json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false});
        OwnTool { name, description, schema, reads }
    };
    let ask = tool(
        ASK,
        true,
        "Asks the user one question with buttons for the answers. This ends your turn. Only for decisions that you cannot make \
         yourself.",
        &["question"],
        json!({"question": {"type": "string"},
            "options": {"type": "array", "items": {"type": "string"}, "description": "2 to 4 short answers, the best first"}}),
    );
    let mut all = vec![ask];
    // It has the list of tasks for this.
    if !planner {
        all.push(tool(
            PLAN,
            true,
            "Shows the user a plan to agree to, before large work or if the user wants one. This ends your turn.",
            &["plan"],
            json!({"plan": {"type": "string", "description": "Markdown"}}),
        ));
        all.push(tool(
            STEPS,
            true,
            "Shows the user your steps, for work with three or more of them. Call it again with only `current` whenever you begin \
             the next step, and with the number after the last one when all is done.",
            &["current"],
            json!({"steps": {"type": "array", "items": {"type": "string"}, "description": "All steps, a few words each"},
                "current": {"type": "integer", "description": "Number of the step that you begin now, from 1"}}),
        ));
    }
    all
}

fn cut(text: &str, limit: usize) -> String {
    text.trim().chars().take(limit).collect()
}

/// Models write lists as text, or an object for each entry.
fn list(value: &Value) -> Vec<String> {
    let parsed = value.as_str().and_then(|text| serde_json::from_str::<Vec<Value>>(text).ok());
    let lines = |text: &str| text.lines().map(|line| line.trim_start_matches(['-', '*', ' ']).into()).collect();
    let entry = |value: &Value| {
        let named = ["label", "title", "text", "step", "content"].iter().find_map(|key| value[*key].as_str());
        value.as_str().or(named).map(|text| cut(text, OPTION))
    };
    let all: Vec<String> = match (&parsed, value) {
        (Some(all), _) => all.iter().filter_map(entry).collect(),
        (_, Value::Array(all)) => all.iter().filter_map(entry).collect(),
        (_, Value::String(text)) => lines(text),
        _ => Vec::new(),
    };
    all.into_iter().filter(|text| !text.is_empty()).collect()
}

/// What the call shows to the user. `known` are the steps from before.
fn entry(name: &str, input: &Value, known: Option<Vec<String>>) -> Result<Entry> {
    let text = |key: &str| {
        let text = cut(input[key].as_str().unwrap_or_default(), TEXT);
        if text.is_empty() { bail!("{key} is missing") } else { Ok(text) }
    };
    Ok(match name {
        ASK => {
            let mut options = list(&input["options"]);
            options.truncate(OPTIONS);
            Entry::Question { text: text("question")?, options, plan: false }
        }
        PLAN => Entry::Question { text: text("plan")?, options: Vec::new(), plan: true },
        STEPS => {
            let mut steps = list(&input["steps"]);
            steps.truncate(MOST_STEPS);
            if steps.is_empty() {
                steps = known.context("steps is missing; name all steps first")?;
            }
            let current = &input["current"];
            let current = current.as_u64().or_else(|| current.as_str()?.trim().parse().ok()).unwrap_or(1);
            Entry::Steps { current: (current.max(1) as usize).min(steps.len() + 1), steps }
        }
        _ => bail!("there is no such tool"),
    })
}

pub fn call(hub: &Hub, (session, turn): (&str, i64), name: &str, input: &Value) -> Result<String> {
    let entry = entry(name, input, hub.db.steps(session)?)?;
    let answer = match &entry {
        Entry::Steps { steps, current } if *current > steps.len() => "All steps are done.".into(),
        Entry::Steps { steps, current } => format!("The user sees that you are at step {current}: {}", steps[current - 1]),
        _ => END.into(),
    };
    hub.db.append(session, Some(turn), &entry)?;
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_write_choices_in_many_ways() {
        let options = |options: Value| match entry(ASK, &json!({"question": "Which?", "options": options}), None).unwrap() {
            Entry::Question { options, .. } => options,
            _ => unreachable!(),
        };
        for way in [
            json!(["a", "b"]),
            json!([{"label": "a", "description": "x"}, {"label": "b"}]),
            json!("[\"a\", \"b\"]"),
            json!("- a\n- b"),
        ] {
            assert_eq!(options(way), ["a", "b"]);
        }
        assert!(options(Value::Null).is_empty());
        assert!(entry(ASK, &json!({"question": " "}), None).is_err());
    }

    #[test]
    fn steps_stay_known() {
        let first = entry(STEPS, &json!({"steps": ["a", "b"], "current": 1}), None).unwrap();
        assert_eq!(first, Entry::Steps { steps: vec!["a".into(), "b".into()], current: 1 });
        let known = Some(vec!["a".to_owned(), "b".into()]);
        let last = entry(STEPS, &json!({"current": "9"}), known).unwrap();
        assert_eq!(last, Entry::Steps { steps: vec!["a".into(), "b".into()], current: 3 });
        assert!(entry(STEPS, &json!({"current": 2}), None).is_err());
    }
}
