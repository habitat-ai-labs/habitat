use super::{exact_ids, unit};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(super) const LIMIT: usize = 3;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Case {
    pub id: String,
    pub source: String,
    pub reason: String,
    #[serde(skip_deserializing)]
    pub evidence: Option<unit::Evidence>,
}

impl Case {
    pub fn outcome(&self) -> &'static str {
        if self.source.is_empty() {
            return "skipped";
        }
        match self.evidence.as_ref().map(|e| e.outcome) {
            Some("failed_then_passed") => "reproduced_fixed",
            Some("failed") => "reproduced",
            Some("passed" | "passed_both") => "not_reproduced",
            Some("failed_both") => "still_failing",
            Some("regression") => "regression",
            Some(_) => "error",
            None => "not_run",
        }
    }

    pub fn description(&self) -> String {
        let text = match self.outcome() {
            "reproduced_fixed" => {
                "Reproduced on the PR head. The same test passed with this fix alone."
            }
            "reproduced" => "Reproduced on the PR head. No individual fix was tested.",
            "not_reproduced"
                if self
                    .evidence
                    .as_ref()
                    .is_some_and(|e| e.outcome == "passed_both") =>
            {
                "The test passed both on the PR head and with this fix alone. It did not reproduce the bug."
            }
            "not_reproduced" => "The test passed on the PR head. No individual fix was tested.",
            "still_failing" => "The test failed both on the PR head and with this fix alone.",
            "regression" => "The test passed on the PR head and failed with this fix alone.",
            "skipped" => "The agent skipped this finding. No test was generated.",
            "not_run" => "The generated test did not run.",
            _ => "The test could not complete. Evidence is inconclusive.",
        };
        let note = self
            .evidence
            .as_ref()
            .map_or("", unit::Evidence::recovery_note);
        format!("{text}{note}")
    }

    pub fn incomplete(&self) -> bool {
        matches!(
            self.outcome(),
            "error" | "not_run" | "still_failing" | "regression"
        )
    }
}

pub(super) fn schema() -> Value {
    json!({"type":"object","required":["cases"],"additionalProperties":false,
    "properties":{"cases":{"type":"array","maxItems":LIMIT,"items":{
        "type":"object","additionalProperties":false,"required":["id","source","reason"],
        "properties":{"id":{"type":"string","pattern":"^F[0-9]+$"},
            "source":{"type":"string","maxLength":16384},
            "reason":{"type":"string","minLength":1,"maxLength":1024}}
    }}}})
}

pub(super) fn parse<'a>(
    text: &str,
    ids: impl Iterator<Item = &'a str>,
) -> Result<Vec<Case>, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Export {
        cases: Vec<Case>,
    }
    let Export { cases } = serde_json::from_str(text).map_err(|e| e.to_string())?;
    exact_ids(ids, cases.iter().map(|case| case.id.as_str()))?;
    if cases.len() > LIMIT
        || cases.iter().any(|c| {
            c.reason.trim().is_empty()
                || c.reason.len() > 1024
                || c.source.len() > 16384
                || c.source.contains('\0')
                || (!c.source.is_empty() && c.source.trim().is_empty())
        })
    {
        return Err("invalid regression source or reason".into());
    }
    Ok(cases)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_generated_cases_before_execution() {
        let parse_one =
            |cases: Value| parse(&json!({"cases":cases}).to_string(), ["F1"].into_iter());
        let skip = json!({"id":"F1","source":"","reason":"needs a database"});
        assert_eq!(parse_one(json!([skip])).unwrap()[0].outcome(), "skipped");
        assert!(parse_one(json!([])).is_err());
        assert!(parse_one(json!([skip, skip])).is_err());
        for bad in [
            json!({"id":"F2"}),
            json!({"source":" "}),
            json!({"source":"x".repeat(16385)}),
            json!({"command":"true"}),
            json!({"reason":""}),
            json!({"evidence":null}),
        ] {
            let mut item = skip.clone();
            item.as_object_mut()
                .unwrap()
                .extend(bad.as_object().unwrap().clone());
            assert!(parse_one(json!([item])).is_err());
        }
    }
}
