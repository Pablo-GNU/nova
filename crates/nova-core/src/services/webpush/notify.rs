use crate::services::notice_engine::Notice;
use super::Urgency;

fn payload(notice: &Notice, open: usize) -> serde_json::Value {
    let node: String = notice.node.chars()
        .map(|c| if c.is_control() { ' ' } else { c }).collect();
    serde_json::json!({"title": format!("Nova · {node}"), "body": notice.body,
        "tag": notice.identity, "silent": notice.silent, "count": open})
}
fn delivery(notice: &Notice) -> (u32, Urgency) {
    let important = notice.kind == "needs_you" || notice.permission;
    let ttl = if important { 86400 } else { 14400 };
    let urgency = if notice.silent { Urgency::Low } else if important { Urgency::High }
        else { Urgency::Normal };
    (ttl, urgency)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample(kind: &str, permission: bool, silent: bool) -> Notice {
        Notice { id: 5, kind: kind.into(), node: "desk\nphone".into(), title: "ignored".into(),
            body: "private summary".into(), silent, identity: "item-5".into(), permission }
    }

    #[test]
    fn payload_and_delivery_tables() {
        for (kind, permission, silent, ttl, urgency) in [
            ("needs_you", false, false, 86400, "High"),
            ("finished", true, false, 86400, "High"),
            ("finished", false, false, 14400, "Normal"),
            ("needs_you", false, true, 86400, "Low"),
            ("finished", false, true, 14400, "Low"),
        ] {
            let notice = sample(kind, permission, silent);
            assert_eq!(payload(&notice, 3), json!({"title":"Nova · desk phone",
                "body":"private summary", "tag":"item-5", "silent":silent,"count":3}));
            let actual = delivery(&notice);
            assert_eq!(actual.0, ttl);
            assert_eq!(format!("{:?}", actual.1), urgency);
        }
    }
}
