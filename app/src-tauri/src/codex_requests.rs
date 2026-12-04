//! Codex's requests that wait on the person (approve a command, answer a question, grant more access), turned into
//! the cards the window already shows for the Ant engine, and the person's answer turned back into what Codex reads.
//! Values in, values out.

use serde_json::{Value, json};

/// A request from Codex that the window shows as a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Run a command or apply a patch.
    Approval,
    /// The model's `request_user_input` questions.
    Question,
    /// More sandbox access (network, folders) for the rest of the turn.
    Permissions,
}

impl Kind {
    pub fn of(method: &str) -> Option<Self> {
        match method {
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => Some(Self::Approval),
            "item/tool/requestUserInput" => Some(Self::Question),
            "item/permissions/requestApproval" => Some(Self::Permissions),
            _ => None,
        }
    }
}

/// The card for a request: the same message with the parameters the window reads (`question`, `options`,
/// `multiSelect` for a question; `command`, `reason`, `cwd` for the rest).
pub fn card(kind: Kind, message: &Value) -> Value {
    let mut card = message.clone();
    let params = &message["params"];
    match kind {
        Kind::Approval => {}
        Kind::Question => {
            let questions = questions(params);
            let text = match questions.as_slice() {
                [only] => only["question"].as_str().unwrap_or_default().to_owned(),
                many => many
                    .iter()
                    .enumerate()
                    .map(|(n, q)| format!("{}. {}", n + 1, q["question"].as_str().unwrap_or_default()))
                    .collect::<Vec<_>>()
                    .join("\n"),
            };
            // The card offers choices for one question; several are answered in one text.
            let options = match questions.as_slice() {
                [only] => only["options"].as_array().cloned().unwrap_or_default(),
                _ => Vec::new(),
            };
            card["params"]["question"] = json!(text);
            card["params"]["options"] = json!(options);
            card["params"]["multiSelect"] = json!(false);
        }
        Kind::Permissions => {
            card["params"]["command"] = json!(describe_access(&params["permissions"]));
        }
    }
    card
}

/// What Codex reads back. `decision` is the window's `accept`, `acceptForSession` or `decline`; `answer` is the
/// text the person gave a question.
pub fn reply(kind: Kind, message: &Value, decision: &str, answer: Option<&str>) -> Result<Value, String> {
    let accepted = match decision {
        "accept" | "acceptForSession" => true,
        "decline" => false,
        _ => return Err("Choose approve or deny for this Codex request.".into()),
    };
    let params = &message["params"];
    Ok(match kind {
        Kind::Approval => json!({"decision": decision}),
        Kind::Question => {
            // A declined question gets no answers, which Codex tells the model as the person not answering.
            let given = answer.map(str::trim).filter(|text| accepted && !text.is_empty());
            let answers: serde_json::Map<String, Value> = questions(params)
                .iter()
                .filter_map(|q| q["id"].as_str())
                .map(|id| (id.to_owned(), json!({"answers": given.map(|text| vec![text]).unwrap_or_default()})))
                .collect();
            json!({"answers": answers})
        }
        Kind::Permissions => {
            let granted = if accepted { params["permissions"].clone() } else { json!({}) };
            let scope = if decision == "acceptForSession" { "session" } else { "turn" };
            json!({"permissions": granted, "scope": scope})
        }
    })
}

fn questions(params: &Value) -> Vec<Value> {
    params["questions"].as_array().cloned().unwrap_or_default()
}

/// The access a permissions request asks for, in words for the card.
fn describe_access(permissions: &Value) -> String {
    let mut wants = Vec::new();
    if permissions["network"]["enabled"] == true {
        wants.push("network access".to_owned());
    }
    let file_system = &permissions["fileSystem"];
    for (key, verb) in [("write", "write"), ("read", "read")] {
        let paths: Vec<&str> = file_system[key].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if !paths.is_empty() {
            wants.push(format!("{verb} {}", paths.join(", ")));
        }
    }
    if wants.is_empty() {
        "Allow more access for this turn".to_owned()
    } else {
        format!("Allow {} for this turn", wants.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(questions: Value) -> Value {
        json!({"id": 7, "method": "item/tool/requestUserInput",
            "params": {"threadId": "t", "turnId": "u", "itemId": "i", "questions": questions}})
    }

    #[test]
    fn one_question_shows_with_its_choices_and_the_answer_goes_back_under_its_id() {
        let message = asked(json!([{"id": "q1", "header": "Branch", "question": "Which branch?",
            "options": [{"label": "main", "description": "default"}, {"label": "dev", "description": ""}]}]));
        let card = card(Kind::Question, &message);
        assert_eq!(card["params"]["question"], "Which branch?");
        assert_eq!(card["params"]["options"][1]["label"], "dev");
        assert_eq!((card["id"].clone(), card["params"]["threadId"].clone()), (json!(7), json!("t")), "the rest stays");
        let reply = reply(Kind::Question, &message, "accept", Some(" dev ")).unwrap();
        assert_eq!(reply, json!({"answers": {"q1": {"answers": ["dev"]}}}));
    }

    #[test]
    fn several_questions_are_asked_together_and_declining_answers_none() {
        let message = asked(json!([
            {"id": "a", "header": "", "question": "Name?", "options": null},
            {"id": "b", "header": "", "question": "Port?", "options": [{"label": "80", "description": ""}]}
        ]));
        let card = card(Kind::Question, &message);
        assert_eq!(card["params"]["question"], "1. Name?\n2. Port?");
        assert_eq!(card["params"]["options"], json!([]), "one text answers both");
        let declined = reply(Kind::Question, &message, "decline", Some("ignored")).unwrap();
        assert_eq!(declined, json!({"answers": {"a": {"answers": []}, "b": {"answers": []}}}));
    }

    #[test]
    fn a_permissions_request_reads_as_what_it_wants_and_grants_exactly_that() {
        let permissions = json!({"network": {"enabled": true}, "fileSystem": {"write": ["C:/data"], "read": null}});
        let message = json!({"id": 9, "method": "item/permissions/requestApproval",
            "params": {"threadId": "t", "turnId": "u", "itemId": "i", "reason": "fetch deps", "permissions": permissions}});
        assert_eq!(card(Kind::Permissions, &message)["params"]["command"], "Allow network access; write C:/data for this turn");
        assert_eq!(
            reply(Kind::Permissions, &message, "accept", None).unwrap(),
            json!({"permissions": permissions, "scope": "turn"})
        );
        assert_eq!(reply(Kind::Permissions, &message, "acceptForSession", None).unwrap()["scope"], "session");
        assert_eq!(reply(Kind::Permissions, &message, "decline", None).unwrap(), json!({"permissions": {}, "scope": "turn"}));
    }

    #[test]
    fn a_command_approval_passes_the_decision_including_for_the_session() {
        let message = json!({"id": 1, "method": "item/commandExecution/requestApproval", "params": {"command": "ls"}});
        assert_eq!(card(Kind::Approval, &message), message);
        assert_eq!(reply(Kind::Approval, &message, "acceptForSession", None).unwrap(), json!({"decision": "acceptForSession"}));
        assert!(reply(Kind::Approval, &message, "maybe", None).is_err());
    }

    #[test]
    fn only_requests_the_window_can_answer_are_kinds() {
        assert_eq!(Kind::of("item/tool/requestUserInput"), Some(Kind::Question));
        assert_eq!(Kind::of("item/permissions/requestApproval"), Some(Kind::Permissions));
        assert_eq!(Kind::of("mcpServer/elicitation/request"), None);
    }
}
