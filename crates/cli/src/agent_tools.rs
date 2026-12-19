//! Tools with which an agent drives its own children: `agent.spawn`,
//! `agent.wait` and `agent.result`. An agent gets them when its owner lets
//! it spawn (`habitat grant NAME --spawn`), and they keep the same rules as
//! `habitat spawn`, `wait` and `result`: a child never holds more than its
//! parent, its budget is set aside from its parent's, and so on.
//!
//! They run on this machine, in the parent's run, whatever its body. What a
//! tool changes in the parent's own history (a child spawned, a budget given
//! back) is recorded in the tool's result, under `recorded`, so the step and
//! its effect are one record: resuming the parent never spawns a child twice
//! nor gives a budget back twice.

use crate::NewAgent;
use crate::tree::{self, ChildReach};
use habitat_core::grants::Permission;
use habitat_core::history::{History, RECORDED};
use habitat_core::when;
use habitat_minds::ToolSpec;
use habitat_runtime::tools::{Tool, WAIT};
use habitat_runtime::{Effect, StepContext};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Name of the tool that spawns a child.
pub const SPAWN: &str = "agent.spawn";
/// Name of the tool that reads what children left.
pub const RESULT: &str = "agent.result";

/// The tools for `parent`, which runs now.
pub fn tools(root: &Path, parent: &str) -> Vec<Box<dyn Tool>> {
    let at = || Place {
        root: root.to_owned(),
        parent: parent.to_owned(),
    };
    vec![
        Box::new(Spawn(at())),
        Box::new(Wait(at())),
        Box::new(Results(at())),
    ]
}

struct Place {
    root: PathBuf,
    parent: String,
}

impl Place {
    fn history(&self) -> Result<History, String> {
        History::open(&self.root, &self.parent).map_err(|e| e.to_string())
    }
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

struct Spawn(Place);

impl Tool for Spawn {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: SPAWN.into(),
            description: "Spawn a child agent to do part of your work: it gets its own body, history and \
                part of your budget (set aside now; what it does not spend comes back when it ends), \
                and no more permissions than you. It starts when this machine has room. Give it a goal \
                and how to check it is done, or a definition file from your workspace (with `inputs` \
                for its {{placeholders}}). Give it files of your workspace with `files`: they \
                are copied to the same place in its workspace before it starts. Its files listed in \
                `exports` reach you under children/<name>/ when it ends. Then `agent.wait` to sleep until your children end, and \
                `agent.result` for what they left. Spawning a name you already spawned does nothing."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "a-z, 0-9, `-`, `_`. Default: <your name>-<definition name>-<step>."},
                    "goal": {"type": "string"},
                    "done_when": {"type": "string", "description": "How you will check its goal is met."},
                    "instructions": {"type": "string", "description": "Its prompt, if no definition file."},
                    "definition": {"type": "string", "description": "A definition file in your workspace (Markdown with frontmatter)."},
                    "inputs": {"type": "object", "additionalProperties": {"type": "string"}},
                    "budget_usd": {"type": "number", "description": "Default: its definition's, else 1, at most what you have left."},
                    "ttl_days": {"type": "integer"},
                    "mind": {"type": "string", "description": "Default: its definition's, else yours."},
                    "allow_domains": {"type": "array", "items": {"type": "string"}, "description": "Domains you reach. Default: yours."},
                    "permissions": {"type": "array", "items": {"type": "string"}, "description": "Of yours, to share: shell, browser, spawn, read:/folder, write:/folder, secret:NAME, mcp:NAME."},
                    "files": {"type": "array", "items": {"type": "string"}, "description": "Files or folders of your workspace to copy into its workspace, at the same paths."}
                }
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::External
    }

    fn call(&self, ctx: &StepContext, input: &Value) -> Result<Value, String> {
        let parent = self.0.history()?;
        let text = |key: &str| input[key].as_str().map(str::to_owned);
        let from = match text("definition") {
            Some(path) => {
                if !habitat_core::definition::valid_export(&path) {
                    return Err(format!("`{path}` is not a file in your workspace"));
                }
                Some(parent.dir().join("workspace").join(path))
            }
            None => None,
        };
        let instructions = text("instructions");
        if from.is_some() && instructions.is_some() {
            return Err("give either `definition` or `instructions`, not both".into());
        }
        let inputs = input["inputs"]
            .as_object()
            .map(|map| {
                map.iter()
                    .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or(&v.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let spec = NewAgent {
            from,
            text: instructions,
            goal: text("goal"),
            done: text("done_when"),
            budget: input["budget_usd"].as_f64(),
            ttl_days: input["ttl_days"].as_u64().map(|d| d as u32),
            mind: text("mind"),
            allow_domains: strings(&input["allow_domains"]),
            inputs,
        };
        let mut reach = ChildReach {
            files: strings(&input["files"]),
            ..ChildReach::default()
        };
        for wanted in strings(&input["permissions"]) {
            let (kind, value) = wanted.split_once(':').unwrap_or((wanted.as_str(), ""));
            match kind {
                "shell" => reach.permissions.push(Permission::Shell),
                "browser" => reach.permissions.push(Permission::Browser),
                "spawn" => reach.spawn = Some((None, None)),
                "read" | "write" => reach.permissions.push(
                    Permission::folder(Path::new(value), kind == "write")
                        .map_err(|e| e.to_string())?,
                ),
                "secret" => reach.permissions.push(Permission::Secret {
                    name: value.to_owned(),
                }),
                "mcp" => reach.permissions.push(Permission::Mcp {
                    name: value.to_owned(),
                }),
                other => return Err(format!("unknown permission `{other}`")),
            }
        }
        let child = tree::make_child(
            &self.0.root,
            &parent,
            text("name"),
            spec,
            reach,
            Some(ctx.step),
        )
        .map_err(|e| e.to_string())??;
        let mut result = json!({
            "spawned": child.name,
            "agent_id": child.child_id,
            "budget_usd": child.budget_usd,
            "starts": if child.has_mind {
                "when this machine has room (the daemon starts it)"
            } else {
                "not until its owner gives it a mind"
            },
        });
        if let Some(left) = child.parent_left_usd {
            result["your_budget_left_usd"] = json!(left);
        }
        if !child.granted.is_empty() {
            result["granted"] = json!(
                child
                    .granted
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            );
        }
        if !child.files.is_empty() {
            result["files"] = json!(child.files);
        }
        if !child.notes.is_empty() {
            result["notes"] = json!(child.notes);
        }
        match child.record {
            Some(record) => result[RECORDED] = json!([record]),
            None => result["already"] = json!(true),
        }
        Ok(result)
    }
}

struct Wait(Place);

impl Tool for Wait {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: WAIT.into(),
            description: "Sleep until your children end, holding no machine. The run ends now; it continues \
                when they have all ended (or the first, with `any`), or at `timeout`, and you are told \
                what they left. Default: all children whose results you have not received."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "children": {"type": "array", "items": {"type": "string"}},
                    "any": {"type": "boolean"},
                    "timeout": {"type": "string", "description": "A duration such as 2h or 1d, or a time. Default: the end of your lifetime."}
                }
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    fn call(&self, _ctx: &StepContext, input: &Value) -> Result<Value, String> {
        let parent = self.0.history()?;
        let children = tree::pick_children(&self.0.root, &parent, &strings(&input["children"]))
            .map_err(|e| e.to_string())?;
        if children.is_empty() {
            return Err("you have no children to wait for".into());
        }
        let any = input["any"].as_bool().unwrap_or(false);
        let waiting = habitat_core::history::Waiting {
            children: children.clone(),
            any,
        };
        if tree::wait_over(&self.0.root, &waiting) {
            return Ok(json!({
                "already_ended": children,
                "next": "Call agent.result to read what they left."
            }));
        }
        let manifest = parent.manifest().map_err(|e| e.to_string())?;
        let until = match input["timeout"].as_str() {
            Some(t) => when::parse(t, when::now()).map_err(|e| e.to_string())?,
            None => when::lifetime_end(
                &parent.lifetime_start().map_err(|e| e.to_string())?,
                manifest.limits.ttl_days,
            )
            .unwrap_or_else(when::now),
        };
        Ok(json!({
            "waiting_for": children,
            "any": any,
            "until": when::format(until),
        }))
    }
}

struct Results(Place);

impl Tool for Results {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: RESULT.into(),
            description: "What your children left: how each ended, what it spent, and the files it \
                exported, copied to children/<name>/ in your workspace. What a child that ended did \
                not spend comes back to your budget. Children still working are shown as such. \
                Default: all your children."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "children": {"type": "array", "items": {"type": "string"}}
                }
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::External
    }

    fn call(&self, _ctx: &StepContext, input: &Value) -> Result<Value, String> {
        let parent = self.0.history()?;
        let named = strings(&input["children"]);
        let names = if named.is_empty() {
            History::children(&self.0.root, &self.0.parent).map_err(|e| e.to_string())?
        } else {
            tree::pick_children(&self.0.root, &parent, &named).map_err(|e| e.to_string())?
        };
        let mut results = Vec::new();
        let mut records = Vec::new();
        for child in &names {
            let (result, record) =
                tree::gather(&self.0.root, &parent, child).map_err(|e| e.to_string())?;
            results.push(result);
            records.extend(record);
        }
        let mut value = json!({"children": results});
        if !records.is_empty() {
            value[RECORDED] = json!(records);
        }
        Ok(value)
    }
}
