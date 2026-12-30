use serde_json::Value;

pub(crate) fn describe(question: &Value, records: &[Value]) -> Option<(Vec<String>, nova_proto::QuestionInfo)> {
    let title = question.get("title")?.as_str()?;
    let options: Vec<String> = question.get("options")?.as_array()?.iter()
        .map(|option| option.as_str().map(str::to_owned)).collect::<Option<_>>()?;
    let (labels, checked, multi, free_text) = if let Some(round) = crate::question_rounds::parse_round(&options) {
        let (labels, checked) = round.options.into_iter().unzip();
        (labels, checked, true, round.free_text)
    } else {
        let mut labels = options;
        let free_text = labels.last().is_some_and(|label| label == "Type something.");
        if free_text { labels.pop(); }
        let checked = vec![false; labels.len()];
        (labels, checked, false, free_text)
    };
    if labels.is_empty() || labels.len() > nova_proto::MAX_ASK_OPTIONS
        || labels.iter().any(|label: &String| label.chars().count() > nova_proto::MAX_ASK_OPTION_CHARS) { return None; }
    let mut info = nova_proto::QuestionInfo { following: vec![],
        multi, checked, free_text, header: None, text: None,
        descriptions: vec![None; labels.len()], position: None, total: None,
    };
    let newest_call = records.iter().rev().filter_map(|record| {
        let message = if record.get("type").and_then(Value::as_str) == Some("message_end") {
            record.get("message")?
        } else { record };
        if message.get("role").and_then(Value::as_str) != Some("assistant") { return None; }
        message.get("content")?.as_array()?.iter().rev().find(|item| {
            item.get("type").and_then(Value::as_str) == Some("toolCall")
                && item.get("name").and_then(Value::as_str) == Some("ask_user_question")
        })
    }).next();
    if let Some(arguments) = newest_call.and_then(|call| call.get("arguments")) {
        let parsed;
        let arguments = if let Some(string) = arguments.as_str() {
            parsed = serde_json::from_str::<Value>(string).ok();
            parsed.as_ref()
        } else { Some(arguments) };
        if let Some(arguments) = arguments {
            if let Some(details) = crate::question_rounds::details_from_tool_call(arguments, title, &labels) {
                info.header = details.header.map(|header| {
                    if header.chars().count() > 80 {
                        format!("{}…", header.chars().take(79).collect::<String>())
                    } else { header }
                });
                info.descriptions = details.descriptions.into_iter().map(|description| {
                    let description = description?;
                    let trimmed = description.trim();
                    if trimmed.is_empty() { return None; }
                    if trimmed.chars().count() > 500 {
                        Some(format!("{}…", trimmed.chars().take(499).collect::<String>()))
                    } else { Some(trimmed.to_owned()) }
                }).collect();
                if let Some(questions) = arguments.get("questions").and_then(Value::as_array) {
                    let index = questions.iter().position(|candidate| {
                        crate::question_rounds::details_from_tool_call(&serde_json::json!({"questions": [candidate]}), title, &labels).is_some()
                    });
                    if let Some(index) = index {
                        info.text = questions[index].get("question").and_then(Value::as_str).map(|text| {
                            let mut end = text.len().min(nova_proto::MAX_ATTENTION_DETAIL_BYTES);
                            while !text.is_char_boundary(end) { end -= 1; }
                            text[..end].to_owned()
                        });
                        if (2..=16).contains(&questions.len()) {
                            info.position = u32::try_from(index + 1).ok();
                            info.total = u32::try_from(questions.len()).ok();
                        }
                    }
                }
            }
        }
    }
    Some((labels, info))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn request(title: &str, options: Value) -> Value {
        json!({"id":"1", "method":"select", "title":title, "options":options})
    }
    fn call(arguments: Value) -> Value {
        json!({"role":"assistant", "content":[{"type":"toolCall", "name":"ask_user_question", "arguments":arguments}]})
    }
    fn item(text: &str, header: &str, a: &str, b: &str) -> Value {
        json!({"question":text, "header":header, "options":[{"label":"A", "description":a}, {"label":"B", "description":b}]})
    }

    #[test]
    fn multi_details_and_checked() {
        let q = request("H: Q", json!(["[ ] A", "[x] B", "Done", "Type something."]));
        let (labels, info) = describe(&q, &[call(json!({"questions":[item("Q", "H", " Alpha ", "  ")]}))]).unwrap();
        assert_eq!(labels, ["A", "B"]);
        assert!(info.multi && info.free_text);
        assert_eq!(info.checked, [false, true]);
        assert_eq!(info.header.as_deref(), Some("H"));
        assert_eq!(info.text.as_deref(), Some("Q"));
        assert_eq!(info.descriptions, [Some("Alpha".into()), None]);
        assert_eq!((info.position, info.total), (None, None));
    }
    #[test]
    fn single_without_records() {
        let (labels, info) = describe(&request("Q", json!(["A", "B", "Type something."])), &[]).unwrap();
        assert_eq!(labels, ["A", "B"]);
        assert!(!info.multi && info.free_text);
        assert_eq!(info.checked, [false, false]);
        assert_eq!((info.header, info.text, info.position, info.total), (None, None, None, None));
        assert_eq!(info.descriptions, [None, None]);
    }
    #[test]
    fn newest_call_only_even_if_nonmatching() {
        let q = request("Q", json!(["A", "B"]));
        let records = [call(json!({"questions":[item("Q", "H", "old", "")]})), call(json!({"questions":[item("other", "H", "new", "")]}))];
        let (_, info) = describe(&q, &records).unwrap();
        assert_eq!((info.header, info.text), (None, None));
        assert_eq!(info.descriptions, [None, None]);
    }
    #[test]
    fn string_arguments_position_and_truncation() {
        let long = "é".repeat(600);
        let args = json!({"questions":[item("first", "H", "", ""), item("Q", "H", &long, ""), item("third", "H", "", "")]});
        let record = json!({"type":"message_end", "message":call(Value::String(args.to_string()))});
        let (_, info) = describe(&request("H: Q", json!(["A", "B"])), &[record]).unwrap();
        assert_eq!((info.position, info.total), (Some(2), Some(3)));
        assert_eq!(info.descriptions[0], Some(format!("{}…", "é".repeat(499))));
        assert_eq!(info.text.as_deref(), Some("Q"));
    }
    #[test]
    fn protocol_limits_metadata_at_utf8_boundaries() {
        let header = "é".repeat(81);
        let text = "a".repeat(nova_proto::MAX_ATTENTION_DETAIL_BYTES - 1) + "é";
        let mut questions = vec![item("other", "H", "", ""); 17];
        questions[0] = item(&text, &header, "", "");
        let title = format!("{header}: {text}");
        let (_, info) = describe(&request(&title, json!(["A", "B"])), &[call(json!({"questions":questions}))]).unwrap();
        assert_eq!(info.header, Some(format!("{}…", "é".repeat(79))));
        assert_eq!(info.text, Some("a".repeat(nova_proto::MAX_ATTENTION_DETAIL_BYTES - 1)));
        assert_eq!((info.position, info.total), (None, None));
    }
    #[test]
    fn rejects_invalid_label_counts_and_lengths() {
        assert!(describe(&request("Q", json!(["Type something."])), &[]).is_none());
        assert!(describe(&request("Q", json!(vec!["A"; nova_proto::MAX_ASK_OPTIONS + 1])), &[]).is_none());
        assert!(describe(&request("Q", json!(["é".repeat(nova_proto::MAX_ASK_OPTION_CHARS + 1)])), &[]).is_none());
    }
}
