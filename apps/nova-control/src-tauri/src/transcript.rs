#[derive(Default)]
pub struct Choices(Vec<(usize, String)>);

impl Choices {
    pub fn record(&mut self, transcript_len: usize, value: String) {
        self.0.push((transcript_len, value));
    }

    pub fn insert_into<T>(&self, messages: &mut Vec<T>, mut choice: impl FnMut(&str) -> T) {
        for (offset, (position, value)) in self.0.iter().enumerate() {
            messages.insert(position + offset, choice(value));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_remain_at_their_original_positions_in_later_snapshots() {
        let mut choices = Choices::default();
        let mut messages = vec!["ping 1", "ping 2"];
        choices.record(messages.len(), "gato".into());
        choices.insert_into(&mut messages, |value| {
            if value == "gato" {
                "gato"
            } else {
                "unexpected"
            }
        });
        assert_eq!(messages, ["ping 1", "ping 2", "gato"]);
        let mut later = vec!["ping 1", "ping 2", "new user", "new reply"];
        choices.record(later.len(), "azul".into());
        choices.insert_into(
            &mut later,
            |value| if value == "gato" { "gato" } else { "azul" },
        );
        assert_eq!(
            later,
            ["ping 1", "ping 2", "gato", "new user", "new reply", "azul"]
        );
    }
}
