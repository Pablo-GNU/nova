pub mod attention;

#[derive(Debug)]
#[allow(dead_code)] // Control is used by the forthcoming control transport.
pub enum Actor {
    Operator,
    Mcp,
    Control(String),
}

impl Actor {
    pub fn as_audit(&self) -> String {
        match self {
            Self::Operator => "operator".into(),
            Self::Mcp => "mcp".into(),
            Self::Control(id) => format!("control:{id}"),
        }
    }
}

#[derive(Debug)]
pub struct ServiceError {
    pub code: String,
    pub message: String,
}

impl From<crate::storage::Error> for ServiceError {
    fn from(error: crate::storage::Error) -> Self {
        let code = match error {
            crate::storage::Error::NotFound { .. } => "not_found",
            crate::storage::Error::InvalidState(_) => "invalid",
            _ => "internal",
        };
        Self {
            code: code.into(),
            message: error.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Actor;

    #[test]
    fn actor_audit_names() {
        assert_eq!(Actor::Operator.as_audit(), "operator");
        assert_eq!(Actor::Mcp.as_audit(), "mcp");
        assert_eq!(
            Actor::Control("win-desktop-control".into()).as_audit(),
            "control:win-desktop-control"
        );
    }
}
