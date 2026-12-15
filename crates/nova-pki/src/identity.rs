/// Role carried in the client certificate (nova-control §4.3). Taken only from the verified
/// certificate, never from peer messages. Absent in a certificate = [`Role::Node`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Node,
    Control,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Node => "node",
            Role::Control => "control",
        }
    }

    pub fn parse(s: &str) -> Option<Role> {
        match s {
            "node" => Some(Role::Node),
            "control" => Some(Role::Control),
            _ => None,
        }
    }
}

pub(crate) const ID_URI_PREFIX: &str = "urn:nova:id:";
pub(crate) const ROLE_URI_PREFIX: &str = "urn:nova:role:";
const MAX_ID_LEN: usize = 128;

/// Node ids: 1-128 chars of `[a-z0-9._-]` with `/` separating non-empty segments (child nodes
/// such as `win-desktop/wsl`, design §2). A control id matches `^[a-z0-9-]+$` (nova-control §4.1:
/// one segment, no `.`, `_` or `/`), at most 128 chars.
pub fn validate_node_id(id: &str) -> Result<(), String> {
    validate_id(id, Role::Node)
}

pub(crate) fn validate_id(id: &str, role: Role) -> Result<(), String> {
    if id.is_empty() || id.len() > MAX_ID_LEN {
        return Err(format!("id must be 1-{MAX_ID_LEN} characters"));
    }
    if role == Role::Control {
        if !id.chars().all(|c| matches!(c, 'a'..='z' | '0'..='9' | '-')) {
            return Err("a control id must match ^[a-z0-9-]+$".into());
        }
        return Ok(());
    }
    if !id
        .chars()
        .all(|c| matches!(c, 'a'..='z' | '0'..='9' | '.' | '_' | '-' | '/'))
    {
        return Err("id may only contain a-z 0-9 . _ - and /".into());
    }
    if id.split('/').any(str::is_empty) {
        return Err("id has an empty path segment".into());
    }
    Ok(())
}
