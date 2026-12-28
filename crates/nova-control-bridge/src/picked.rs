use std::{collections::HashMap, path::PathBuf, time::Instant};

const PICKED_FILE_TTL: std::time::Duration = std::time::Duration::from_secs(30 * 60);
const MAX_PICKED_FILES: usize = 64;

#[derive(Default)]
pub struct PickedFiles {
    files: HashMap<String, (PathBuf, Instant, u64)>,
    next_order: u64,
}
impl PickedFiles {
    fn expire(&mut self, now: Instant) {
        self.files.retain(|_, (_, picked, _)| now.saturating_duration_since(*picked) < PICKED_FILE_TTL);
    }
    pub fn insert(&mut self, token: String, path: PathBuf, now: Instant) {
        self.expire(now);
        if self.files.len() >= MAX_PICKED_FILES {
            if let Some(oldest) = self.files.iter().min_by_key(|(_, (_, _, order))| *order).map(|(token, _)| token.clone()) {
                self.files.remove(&oldest);
            }
        }
        let order = self.next_order;
        self.next_order += 1;
        self.files.insert(token, (path, now, order));
    }
    pub fn get(&mut self, token: &str, now: Instant) -> Option<PathBuf> {
        self.expire(now);
        self.files.get(token).map(|(path, _, _)| path.clone())
    }
    pub fn take(&mut self, token: &str, now: Instant) -> Option<PathBuf> {
        self.expire(now);
        self.files.remove(token).map(|(path, _, _)| path)
    }
}

#[cfg(test)]
mod picked_file_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn tokens_expire_and_oldest_is_evicted() {
        let now = Instant::now();
        let mut files = PickedFiles::default();
        for n in 0..=MAX_PICKED_FILES {
            files.insert(n.to_string(), PathBuf::from(n.to_string()), now);
        }
        assert_eq!(files.files.len(), MAX_PICKED_FILES);
        assert_eq!(files.get("0", now), None);
        assert_eq!(files.get("1", now + PICKED_FILE_TTL - Duration::from_secs(1)), Some(PathBuf::from("1")));
        assert_eq!(files.get("1", now), Some(PathBuf::from("1")));
        assert_eq!(files.get("1", now + PICKED_FILE_TTL), None);
        assert!(files.files.is_empty());
    }

}
