use std::{future::Future, time::Duration};

pub(crate) trait Session: Send {
    fn current(&mut self) -> impl Future<Output = Option<serde_json::Value>> + Send;
    fn changed(&mut self) -> impl Future<Output = ()> + Send;
    fn answer(&mut self, id: &str, value: &str) -> impl Future<Output = Result<bool, String>> + Send;
}
#[derive(Debug, PartialEq)]
pub(crate) enum Failure { Changed, Invalid, Unconfirmed, Timeout }
pub(crate) async fn answer_many(session: &mut impl Session, question_id: &str, wanted: &[String], text: Option<&str>, step_timeout: Duration) -> Result<(), Failure> {
    use crate::question_rounds::{parse_round, Replay, Step};
    use std::collections::HashSet;

    fn select(value: &serde_json::Value) -> Option<(String, String, Vec<String>)> {
        if value["method"].as_str()? != "select" { return None; }
        Some((value["id"].as_str()?.to_owned(), value["title"].as_str()?.to_owned(),
            value["options"].as_array()?.iter().map(|v| v.as_str().map(str::to_owned)).collect::<Option<_>>()?))
    }
    async fn send(session: &mut impl Session, id: &str, value: &str) -> Result<(), Failure> {
        match session.answer(id, value).await { Ok(true) => Ok(()), _ => Err(Failure::Unconfirmed) }
    }
    async fn next(session: &mut impl Session, previous: &str, timeout: Duration) -> Result<serde_json::Value, Failure> {
        tokio::time::timeout(timeout, async {
            loop {
                if let Some(value) = session.current().await {
                    if value["id"].as_str() != Some(previous) { return value; }
                }
                session.changed().await;
            }
        }).await.map_err(|_| Failure::Timeout)
    }
    let first = session.current().await.ok_or(Failure::Changed)?;
    let (mut id, title, mut options) = select(&first).ok_or(Failure::Changed)?;
    if id != question_id { return Err(Failure::Changed); }
    let first_round = parse_round(&options).ok_or(Failure::Changed)?;
    let text = text.filter(|s| !s.trim().is_empty());
    let selected: HashSet<_> = wanted.iter().collect();
    if selected.len() != wanted.len() || wanted.iter().any(|label| !first_round.options.iter().any(|(s, _)| s == label))
        || (wanted.is_empty() && text.is_none()) || (text.is_some() && (!first_round.free_text || wanted.len() == first_round.options.len())) {
        return Err(Failure::Invalid);
    }
    let mut replay = if wanted.is_empty() { None } else { Some(Replay::new(title.clone(), &first_round, wanted).map_err(|_| Failure::Invalid)?) };
    let mut empty_expected = first_round.options.clone();
    loop {
        let round = parse_round(&options).ok_or(Failure::Changed)?;
        if round.free_text != first_round.free_text { return Err(Failure::Changed); }
        let step = if let Some(replay) = &mut replay {
            replay.next(&title, &options).map_err(|_| Failure::Changed)?
        } else {
            if round.options != empty_expected { return Err(Failure::Changed); }
            if let Some(index) = empty_expected.iter().position(|(_, checked)| *checked) {
                empty_expected[index].1 = false;
                Step::Reply(options[index].clone())
            } else { Step::Finish("Done".into()) }
        };
        match step {
            Step::Reply(reply) => {
                send(session, &id, &reply).await?;
                if replay.as_ref().is_some_and(|r| r.ended_early()) { return Ok(()); }
                let value = next(session, &id, step_timeout).await?;
                let (new_id, new_title, new_options) = select(&value).ok_or(Failure::Changed)?;
                if new_title != title { return Err(Failure::Changed); }
                id = new_id; options = new_options;
            }
            Step::Finish(reply) => {
                if let Some(text) = text {
                    send(session, &id, "Type something.").await?;
                    let value = next(session, &id, step_timeout).await?;
                    if value["method"].as_str() != Some("input") || value["title"].as_str() != Some(&title) { return Err(Failure::Changed); }
                    let input_id = value["id"].as_str().ok_or(Failure::Changed)?;
                    return send(session, input_id, text).await;
                }
                return send(session, &id, &reply).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    struct Fake {
        checked: [bool; 4], id: usize, title: &'static str, input: bool, closed: bool,
        sent: Vec<(String, String)>, change_title: bool, unconfirmed: bool, stall: bool,
    }
    impl Fake {
        fn new() -> Self { Self { checked: [false; 4], id: 0, title: "Question", input: false, closed: false, sent: vec![], change_title: false, unconfirmed: false, stall: false } }
    }
    impl Session for Fake {
        async fn current(&mut self) -> Option<Value> {
            if self.closed { return None; }
            let options: Vec<_> = ["A", "B", "C", "D"].iter().zip(self.checked).map(|(label, checked)| format!("{} {label}", if checked { "[x]" } else { "[ ]" })).chain(["Done".into(), "Type something.".into()]).collect();
            Some(json!({"id": self.id.to_string(), "method": if self.input {"input"} else {"select"}, "title": self.title, "options": options}))
        }
        async fn changed(&mut self) { std::future::pending::<()>().await }
        async fn answer(&mut self, id: &str, value: &str) -> Result<bool, String> {
            self.sent.push((id.into(), value.into()));
            assert_eq!(id, self.id.to_string());
            if self.unconfirmed { return Ok(false); }
            if self.stall { return Ok(true); }
            if self.input || value == "Done" { self.closed = true; }
            else if value == "Type something." { self.input = true; self.id += 1; }
            else {
                let options = self.current().await.unwrap()["options"].as_array().unwrap().clone();
                let index = options.iter().position(|v| v.as_str() == Some(value)).unwrap();
                assert!(index < 4);
                self.checked[index] = !self.checked[index];
                if self.checked.iter().all(|v| *v) { self.closed = true; } else { self.id += 1; }
            }
            if self.change_title { self.title = "Other"; }
            Ok(true)
        }
    }
    fn wanted(labels: &[&str]) -> Vec<String> { labels.iter().map(|s| s.to_string()).collect() }
    async fn run(fake: &mut Fake, labels: &[&str], text: Option<&str>) -> Result<(), Failure> { answer_many(fake, "0", &wanted(labels), text, Duration::from_millis(10)).await }
    #[tokio::test]
    async fn question_replay_selections() {
        for (initial, labels) in [([false; 4], vec!["A"]), ([false; 4], vec!["A", "B", "C"]), ([false; 4], vec!["A", "B", "C", "D"]), ([false, true, false, false], vec!["A"])] {
            let mut f = Fake::new(); f.checked = initial;
            assert_eq!(run(&mut f, &labels, None).await, Ok(()));
            assert_eq!(f.checked, ["A", "B", "C", "D"].map(|s| labels.contains(&s)));
            assert!(f.closed);
            assert_eq!(f.sent.last().unwrap().1 == "Done", labels.len() != 4);
        }
    }
    #[tokio::test]
    async fn question_replay_unchecks_before_checking() {
        let mut f = Fake::new();
        f.checked = [false, true, true, true];
        assert_eq!(run(&mut f, &["A"], None).await, Ok(()));
        assert_eq!(f.checked, [true, false, false, false]);
        assert!(f.closed);
        assert_eq!(f.sent.iter().map(|(_, value)| value.as_str()).collect::<Vec<_>>(),
            vec!["[x] B", "[x] C", "[x] D", "[ ] A", "Done"]);
    }
    #[tokio::test]
    async fn question_replay_text() {
        for labels in [&[][..], &["A", "C"][..]] {
            let mut f = Fake::new();
            assert_eq!(run(&mut f, labels, Some("hello")).await, Ok(()));
            assert_eq!(f.checked, ["A", "B", "C", "D"].map(|s| labels.contains(&s)));
            assert_eq!(f.sent[f.sent.len()-2].1, "Type something.");
            assert_eq!(f.sent.last().unwrap().1, "hello"); assert!(f.closed);
        }
    }
    #[tokio::test]
    async fn question_replay_invalid_sends_nothing() {
        for (labels, text) in [(vec!["A", "B", "C", "D"], Some("hello")), (vec![], None), (vec!["Z"], None), (vec!["A", "A"], None), (vec![], Some("  "))] {
            let mut f = Fake::new(); assert_eq!(run(&mut f, &labels, text).await, Err(Failure::Invalid)); assert!(f.sent.is_empty()); assert_eq!(f.checked, [false; 4]);
        }
    }
    #[tokio::test]
    async fn question_replay_changed_and_unconfirmed() {
        let mut f = Fake::new(); f.id = 1; assert_eq!(run(&mut f, &["A"], None).await, Err(Failure::Changed)); assert!(f.sent.is_empty());
        let mut f = Fake::new(); f.change_title = true; assert_eq!(run(&mut f, &["A", "B"], None).await, Err(Failure::Changed)); assert_eq!(f.sent.len(), 1);
        let mut f = Fake::new(); f.unconfirmed = true; assert_eq!(run(&mut f, &["A"], None).await, Err(Failure::Unconfirmed)); assert_eq!(f.sent.len(), 1);
    }
    #[tokio::test(start_paused = true)]
    async fn question_replay_timeout() {
        let mut f = Fake::new(); f.stall = true; assert_eq!(run(&mut f, &["A"], None).await, Err(Failure::Timeout)); assert_eq!(f.sent.len(), 1);
    }
}
