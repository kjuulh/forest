#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    ReadOnly,
    Plan,
    ReadWrite,
}

#[derive(Debug, Clone, Copy)]
pub enum Operation {
    Get,
    Lock,
    Unlock,
    Write,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "ro",
            Self::Plan => "plan",
            Self::ReadWrite => "rw",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "ro" => Some(Self::ReadOnly),
            "plan" => Some(Self::Plan),
            "rw" => Some(Self::ReadWrite),
            _ => None,
        }
    }

    pub fn allows(self, operation: Operation) -> bool {
        match operation {
            Operation::Get => true,
            Operation::Lock | Operation::Unlock => matches!(self, Self::Plan | Self::ReadWrite),
            Operation::Write => self == Self::ReadWrite,
        }
    }

    // Lock IDs appear in conflict responses. Only writers may act on an ID alone.
    pub fn required_owner(self, principal: &str) -> Option<&str> {
        (self != Self::ReadWrite).then_some(principal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_writer_can_write_state_or_unlock_another_session() {
        for (scope, lock, write, owner) in [
            (Scope::ReadOnly, false, false, Some("session")),
            (Scope::Plan, true, false, Some("session")),
            (Scope::ReadWrite, true, true, None),
        ] {
            assert!(scope.allows(Operation::Get));
            assert_eq!(scope.allows(Operation::Lock), lock);
            assert_eq!(scope.allows(Operation::Unlock), lock);
            assert_eq!(scope.allows(Operation::Write), write);
            assert_eq!(scope.required_owner("session"), owner);
        }
    }
}
