//! Per-control notification voice interaction; transport and persistence stay with the caller.
use nova_proto::ControlAttentionItem;
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language { Spanish, English }

fn normalize(text: &str) -> String {
    text.to_lowercase().chars().map(|c| match c {
        'á' | 'à' | 'ä' => 'a', 'é' | 'è' | 'ë' => 'e', 'í' | 'ì' | 'ï' => 'i',
        'ó' | 'ò' | 'ö' => 'o', 'ú' | 'ù' | 'ü' => 'u',
        c if c.is_alphanumeric() => c, _ => ' ',
    }).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Recognize a whole-utterance request, not a mention or an unrelated command.
pub fn intent(text: &str) -> Option<Language> {
    let normalized = normalize(text);
    let text = normalized.strip_prefix("oye nova ").or_else(|| normalized.strip_prefix("hey nova ")).or_else(|| normalized.strip_prefix("nova ")).unwrap_or(&normalized);
    match text {
        "dime las notificaciones" | "dime mis notificaciones" | "que notificaciones tengo" | "leeme las notificaciones" | "leeme mis notificaciones" | "muestra mis notificaciones" | "muestrame las notificaciones" | "cuales son mis notificaciones" => Some(Language::Spanish),
        "read my notifications" | "read the notifications" | "read me my notifications" | "what notifications do i have" | "show me the notifications" | "show me my notifications" | "tell me my notifications" => Some(Language::English),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action { Ignored, Waiting, Speak(String), Answer { attention_id: i64, value: String }, Dismiss { attention_id: i64 } }

/// One instance per control. Answer actions are requests, not confirmation of success.
#[derive(Default)]
pub struct Session { reading: Option<Reading> }
struct Reading { language: Language, items: Vec<ControlAttentionItem>, index: usize, withdrawn: HashSet<i64>, awaiting: bool, left_pending: bool }

impl Session {
    pub fn is_reading(&self) -> bool { self.reading.is_some() }
    pub fn current_id(&self) -> Option<i64> { self.reading.as_ref().and_then(|reading| reading.items.get(reading.index)).map(|item| item.id) }
    pub fn start(&mut self, text: &str, items: Vec<ControlAttentionItem>) -> Option<String> {
        let language = intent(text)?;
        self.reading = Some(Reading { language, items: items.into_iter().filter(|item| item.resolved_at.is_none() && super::attention::visible(&item.kind)).collect(), index: 0, withdrawn: HashSet::new(), awaiting: false, left_pending: false });
        Some(self.current())
    }
    fn current(&mut self) -> String {
        let reading = self.reading.as_mut().expect("reading");
        while reading.index < reading.items.len() && reading.withdrawn.contains(&reading.items[reading.index].id) { reading.index += 1; }
        if reading.index == reading.items.len() {
            let text = match (reading.language, reading.left_pending) { (Language::Spanish, false) => "No tienes notificaciones pendientes.", (Language::Spanish, true) => "No hay más notificaciones en esta ronda.", (Language::English, false) => "You have no pending notifications.", (Language::English, true) => "There are no more notifications in this round." };
            self.reading = None;
            return text.into();
        }
        let item = &reading.items[reading.index];
        let question = item.detail.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or(&item.title);
        let mut text = match reading.language {
            Language::Spanish => format!("Nodo {}, sesión {}. {}", item.node, item.session, question),
            Language::English => format!("Node {}, session {}. {}", item.node, item.session, question),
        };
        if let Some(options) = &item.options { for (index, option) in options.iter().enumerate() { text.push_str(&format!(" {}. {}.", index + 1, option)); } }
        text
    }
    /// Apply resolved_ids from attention.changed. A current, unanswered item advances immediately.
    pub fn withdraw(&mut self, ids: &[i64]) -> Option<String> {
        let reading = self.reading.as_mut()?;
        reading.withdrawn.extend(ids.iter().copied());
        if !reading.awaiting && reading.items.get(reading.index).is_some_and(|item| reading.withdrawn.contains(&item.id)) { Some(self.current()) } else { None }
    }
    /// Reconcile the snapshot after lost change events.
    pub fn reconcile(&mut self, pending: &[ControlAttentionItem]) -> Option<String> {
        let open: HashSet<i64> = pending.iter().map(|item| item.id).collect();
        let missing: Vec<i64> = self.reading.as_ref()?.items.iter().filter(|item| !open.contains(&item.id)).map(|item| item.id).collect();
        self.withdraw(&missing)
    }
    pub fn input(&mut self, text: &str) -> Action {
        let Some(reading) = self.reading.as_mut() else { return Action::Ignored };
        let normalized = normalize(text);
        if matches!(normalized.as_str(), "salir" | "basta" | "luego" | "stop" | "exit" | "cancelar" | "sal" | "quit") {
            let message = match reading.language { Language::Spanish => "Salgo de las notificaciones.", Language::English => "Leaving notifications." };
            self.reading = None;
            return Action::Speak(message.into());
        }
        if reading.awaiting { return Action::Waiting; }
        if matches!(normalized.as_str(), "siguiente" | "salta" | "saltar" | "next" | "skip") {
            reading.left_pending = true;
            reading.index += 1;
            return Action::Speak(self.current());
        }
        if matches!(reading.items[reading.index].kind.as_str(), "finished" | "failed") {
            if matches!(normalized.as_str(), "vale" | "visto" | "ok" | "okay" | "entendido" | "de acuerdo") {
                reading.awaiting = true;
                return Action::Dismiss { attention_id: reading.items[reading.index].id };
            }
            return Action::Speak(match reading.language { Language::Spanish => "Di vale para marcar como vista, siguiente para saltar o salir.", Language::English => "Say OK to mark it seen, next to skip, or exit." }.into());
        }
        let item = &reading.items[reading.index];
        if crate::daemon::skill_proposals::is_proposal(&item.session) {
            return Action::Speak("Las propuestas de skills se aprueban en la pantalla de Control.".into());
        }
        if crate::daemon::secret_proposals::is_proposal(&item.session) {
            return Action::Speak("Las propuestas de secretos se aprueban en la pantalla de Control.".into());
        }
        if item.session.starts_with("nova.action.") {
            return Action::Speak("Esta acción se aprueba en la pantalla de Control.".into());
        }
        let options = item.options.as_deref().unwrap_or(&[]);
        let value = if options.is_empty() {
            if text.trim().is_empty() { return Action::Speak(prompt(reading.language).into()); }
            text.trim().to_owned()
        } else {
            let number_text = normalized.strip_prefix("opcion ").or_else(|| normalized.strip_prefix("option ")).or_else(|| normalized.strip_prefix("la ")).or_else(|| normalized.strip_prefix("el ")).unwrap_or(&normalized);
            let number = number_text.parse::<usize>().ok().or_else(|| match number_text { "uno" | "una" | "one" => Some(1), "dos" | "two" => Some(2), "tres" | "three" => Some(3), "cuatro" | "four" => Some(4), "cinco" | "five" => Some(5), _ => None });
            let selected = number.and_then(|n| n.checked_sub(1)).and_then(|n| options.get(n)).or_else(|| options.iter().find(|option| normalize(option) == normalized));
            let Some(selected) = selected else { return Action::Speak(prompt(reading.language).into()); };
            selected.clone()
        };
        reading.awaiting = true;
        Action::Answer { attention_id: item.id, value }
    }
    /// Called only after the existing attention answer path confirms or rejects the request.
    pub fn answer_outcome(&mut self, confirmed: bool) -> Option<String> {
        let (outcome, next) = self.answer_outcome_parts(confirmed)?;
        Some(match next { Some((_, text)) => format!("{outcome} {text}"), None => outcome })
    }
    pub fn answer_outcome_parts(&mut self, confirmed: bool) -> Option<(String, Option<(i64, String)>)> {
        let reading = self.reading.as_mut()?;
        if !reading.awaiting { return None; }
        let finished = reading.items.get(reading.index).is_some_and(|item| matches!(item.kind.as_str(), "finished" | "failed"));
        let result = match (reading.language, confirmed, finished) {
            (Language::Spanish, true, true) => "Notificación vista.",
            (Language::Spanish, false, true) => "No se pudo marcar como vista; sigue pendiente.",
            (Language::English, true, true) => "Notification marked seen.",
            (Language::English, false, true) => "Could not mark it seen; it remains pending.",
            (Language::Spanish, true, false) => "Notificación respondida.",
            (Language::Spanish, false, false) => "No se pudo responder; sigue pendiente.",
            (Language::English, true, false) => "Notification answered.",
            (Language::English, false, false) => "Could not answer; it remains pending.",
        };
        reading.awaiting = false;
        reading.left_pending |= !confirmed;
        reading.index += 1;
        let next = self.current();
        match self.current_id() {
            Some(id) => Some((result.into(), Some((id, next)))),
            None => Some((format!("{result} {next}"), None)),
        }
    }
}
fn prompt(language: Language) -> &'static str { match language { Language::Spanish => "No te he entendido; di el número de la opción, siguiente o salir.", Language::English => "I didn't understand; say the option number, next or exit." } }
