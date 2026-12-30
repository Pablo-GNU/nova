use std::collections::HashSet;

#[derive(Debug, PartialEq)]
pub(crate) struct Round { pub options: Vec<(String, bool)>, pub free_text: bool }
pub(crate) fn parse_round(options: &[String]) -> Option<Round> {
    let mut end = options.len();
    let free_text = options.last().is_some_and(|s| s == "Type something.");
    if free_text { end -= 1; }
    if end == 0 || options[end - 1] != "Done" { return None; }
    end -= 1;
    if end == 0 { return None; }
    let mut seen = HashSet::new();
    let mut rows = Vec::with_capacity(end);
    for row in &options[..end] {
        let (label, checked) = if let Some(label) = row.strip_prefix("[ ] ") { (label, false) }
            else if let Some(label) = row.strip_prefix("[x] ") { (label, true) }
            else { return None };
        if !seen.insert(label) { return None; }
        rows.push((label.to_owned(), checked));
    }
    Some(Round { options: rows, free_text })
}
#[derive(Debug, PartialEq)]
pub(crate) enum ReplayError { InvalidSelection, Unexpected, TooManyRounds }
#[derive(Debug, PartialEq)]
pub(crate) enum Step { Reply(String), Finish(String) }
pub(crate) struct Replay {
    title: String,
    expected: Vec<(String, bool)>,
    wanted: Vec<bool>,
    steps: usize,
    early: bool,
}
impl Replay {
    pub(crate) fn new(title: String, first: &Round, wanted: &[String]) -> Result<Self, ReplayError> {
        let labels: HashSet<_> = first.options.iter().map(|(label, _)| label).collect();
        let selected: HashSet<_> = wanted.iter().collect();
        if wanted.is_empty() || selected.len() != wanted.len() || !selected.is_subset(&labels)
            || labels.len() != first.options.len() { return Err(ReplayError::InvalidSelection); }
        Ok(Self { title, expected: first.options.clone(), wanted: first.options.iter().map(|(label, _)| selected.contains(label)).collect(), steps: 0, early: false })
    }
    pub(crate) fn next(&mut self, title: &str, options: &[String]) -> Result<Step, ReplayError> {
        if self.steps >= self.expected.len().saturating_mul(2).saturating_add(1) { return Err(ReplayError::TooManyRounds); }
        let round = parse_round(options).ok_or(ReplayError::Unexpected)?;
        if title != self.title || round.options != self.expected { return Err(ReplayError::Unexpected); }
        self.steps += 1;
        self.early = false;
        let mismatch = round.options.iter().zip(&self.wanted).position(|((_, checked), wanted)| *checked && !*wanted)
            .or_else(|| round.options.iter().zip(&self.wanted).position(|((_, checked), wanted)| !*checked && *wanted));
        if let Some(index) = mismatch {
            let reply = options[index].clone();
            self.expected[index].1 = !self.expected[index].1;
            self.early = self.expected.iter().all(|(_, checked)| *checked) && self.wanted.iter().all(|wanted| *wanted);
            Ok(Step::Reply(reply))
        } else { Ok(Step::Finish("Done".into())) }
    }
    pub(crate) fn ended_early(&self) -> bool { self.early }
}
#[derive(Debug, PartialEq)]
pub(crate) struct Details { pub multi: bool, pub header: Option<String>, pub descriptions: Vec<Option<String>> }
pub(crate) fn details_from_tool_call(arguments: &serde_json::Value, title: &str, labels: &[String]) -> Option<Details> {
    let mut found = None;
    for question in arguments.get("questions")?.as_array()? {
        let Some(text) = question.get("question").and_then(|v| v.as_str()) else { continue };
        let header = question.get("header").and_then(|v| v.as_str());
        let matches_title = title == text || header.is_some_and(|h| title == format!("{h}: {text}"));
        if !matches_title { continue; }
        let Some(options) = question.get("options").and_then(|v| v.as_array()) else { continue };
        if options.len() != labels.len() || !options.iter().zip(labels).all(|(option, label)| option.get("label").and_then(|v| v.as_str()) == Some(label)) { continue; }
        if found.is_some() { return None; }
        found = Some(Details { multi: question.get("multiSelect").and_then(|v| v.as_bool()).unwrap_or(false), header: header.map(str::to_owned), descriptions: options.iter().map(|option| option.get("description").and_then(|v| v.as_str()).map(str::to_owned)).collect() });
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    fn strings(items: &[&str]) -> Vec<String> { items.iter().map(|s| s.to_string()).collect() }
    fn rows(states: &[bool]) -> Vec<String> {
        let mut v: Vec<_> = ["A", "B", "C", "D"].iter().zip(states).map(|(s, b)| format!("{} {s}", if *b { "[x]" } else { "[ ]" })).collect();
        v.extend(strings(&["Done", "Type something."])); v
    }
    #[test]
    fn parsing() {
        assert_eq!(parse_round(&strings(&["A", "B", "Type something."])), None);
        assert_eq!(parse_round(&strings(&["[ ] A", "[x] B", "Done", "Type something."])), Some(Round { options: vec![("A".into(), false), ("B".into(), true)], free_text: true }));
        for input in [&["[ ] A", "B", "Done"][..], &["[ ] A"][..], &["[ ] A", "[x] A", "Done"][..]] { assert_eq!(parse_round(&strings(input)), None); }
        assert_eq!(parse_round(&strings(&["[ ] [x] A", "[x] Done", "Done"])).unwrap().options, vec![("[x] A".into(), false), ("Done".into(), true)]);
    }
    #[test]
    fn simulated_loop() {
        for wanted in [&["A"][..], &["A", "C"][..], &["A", "B", "C", "D"][..]] {
            let mut state = [false, true, false, false];
            let first = parse_round(&rows(&state)).unwrap();
            let mut replay = Replay::new("H: Q".into(), &first, &strings(wanted)).unwrap();
            loop {
                let options = rows(&state);
                match replay.next("H: Q", &options).unwrap() {
                    Step::Reply(reply) => { let index = options.iter().position(|o| o == &reply).unwrap(); state[index] = !state[index]; if state.iter().all(|v| *v) { assert!(replay.ended_early()); break; } }
                    Step::Finish(reply) => { assert_eq!(reply, "Done"); assert!(!replay.ended_early()); break; }
                }
            }
            for (label, checked) in ["A", "B", "C", "D"].iter().zip(state) { assert_eq!(checked, wanted.contains(label)); }
        }
    }
    #[test]
    fn removes_unwanted_before_adding_wanted() {
        for (initial, wanted, expected) in [
            (vec![true, false], vec!["B"], vec!["[x] A", "[ ] B", "Done"]),
            (vec![false, true, true], vec!["A"], vec!["[x] B", "[x] C", "[ ] A", "Done"]),
        ] {
            let mut state = initial;
            let first = parse_round(&rows(&state)).unwrap();
            let mut replay = Replay::new("Q".into(), &first, &strings(&wanted)).unwrap();
            for expected_reply in expected {
                let options = rows(&state);
                match replay.next("Q", &options).unwrap() {
                    Step::Reply(reply) => {
                        assert_eq!(reply, expected_reply);
                        let index = options.iter().position(|option| option == &reply).unwrap();
                        state[index] = !state[index];
                        assert!(!state.iter().all(|checked| *checked));
                    }
                    Step::Finish(reply) => assert_eq!(reply, expected_reply),
                }
            }
        }
    }
    #[test]
    fn rejects_invalid_and_changed_rounds() {
        let first = parse_round(&rows(&[false; 4])).unwrap();
        for wanted in [&[][..], &["Z"][..], &["A", "A"][..]] { assert!(Replay::new("Q".into(), &first, &strings(wanted)).is_err()); }
        let mut r = Replay::new("Q".into(), &first, &strings(&["A"])).unwrap();
        assert_eq!(r.next("wrong", &rows(&[false; 4])), Err(ReplayError::Unexpected));
        let mut r = Replay::new("Q".into(), &first, &strings(&["A"])).unwrap();
        let mut changed = rows(&[false; 4]); changed[1] = "[ ] Z".into();
        assert_eq!(r.next("Q", &changed), Err(ReplayError::Unexpected));
        let mut r = Replay::new("Q".into(), &first, &strings(&["A"])).unwrap();
        assert!(matches!(r.next("Q", &rows(&[false; 4])), Ok(Step::Reply(_))));
        assert_eq!(r.next("Q", &rows(&[false; 4])), Err(ReplayError::Unexpected));
    }
    #[test]
    fn step_limit() {
        let first = parse_round(&rows(&[false; 4])).unwrap();
        let mut r = Replay::new("Q".into(), &first, &strings(&["A"])).unwrap();
        // Repeated valid matching rounds still consume the hard limit.
        assert!(matches!(r.next("Q", &rows(&[false; 4])), Ok(Step::Reply(_))));
        for _ in 1..9 { assert!(matches!(r.next("Q", &rows(&[true, false, false, false])), Ok(Step::Finish(_)))); }
        assert_eq!(r.next("Q", &rows(&[true, false, false, false])), Err(ReplayError::TooManyRounds));
    }
    #[test]
    fn details() {
        let q = serde_json::json!({"question":"Q", "header":"H", "multiSelect":true, "options":[{"label":"A", "description":"Alpha"}, {"label":"B"}]});
        let labels = strings(&["A", "B"]);
        assert_eq!(details_from_tool_call(&serde_json::json!({"questions":[q.clone()]}), "H: Q", &labels), Some(Details { multi:true, header:Some("H".into()), descriptions:vec![Some("Alpha".into()), None] }));
        assert_eq!(details_from_tool_call(&serde_json::json!({"questions":[q.clone(),q]}), "H: Q", &labels), None);
        assert_eq!(details_from_tool_call(&serde_json::json!({"questions":[]}), "H: Q", &labels), None);
    }
}
