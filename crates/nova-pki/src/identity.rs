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
/// such as `win-desktop/wsl`, design §2). A control id is a single segment (nova-control §4.1).
pub(crate) fn validate_id(id: &str, role: Role) -> Result<(), String> {
    if id.is_empty() || id.len() > MAX_ID_LEN {
        return Err(format!("id must be 1-{MAX_ID_LEN} characters"));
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
    if role == Role::Control && id.contains('/') {
        return Err("a control id cannot contain /".into());
    }
    Ok(())
}
