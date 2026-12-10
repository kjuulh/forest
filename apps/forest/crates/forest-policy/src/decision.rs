use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", content = "route", rename_all = "snake_case")]
pub enum Outcome {
    Approve,
    RequireHuman,
    Deny,
    Route(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    #[serde(flatten)]
    pub outcome: Outcome,
    pub reason: String,
}

impl Decision {
    pub fn require_human(reason: impl Into<String>) -> Self {
        Self {
            outcome: Outcome::RequireHuman,
            reason: reason.into(),
        }
    }
}

/// Strictest wins: deny, require_human, then route or approve. Differing
/// routes, or no decision at all, need a human.
pub fn combine(decisions: &[Decision]) -> Decision {
    let reasons = |pick: &dyn Fn(&Outcome) -> bool| {
        decisions
            .iter()
            .filter(|d| pick(&d.outcome))
            .map(|d| d.reason.as_str())
            .collect::<Vec<_>>()
            .join("; ")
    };
    if decisions.is_empty() {
        return Decision::require_human("no policy decided");
    }
    if decisions.iter().any(|d| d.outcome == Outcome::Deny) {
        return Decision {
            outcome: Outcome::Deny,
            reason: reasons(&|o| *o == Outcome::Deny),
        };
    }
    if decisions.iter().any(|d| d.outcome == Outcome::RequireHuman) {
        return Decision::require_human(reasons(&|o| *o == Outcome::RequireHuman));
    }
    let mut routes: Vec<&str> = decisions
        .iter()
        .filter_map(|d| match &d.outcome {
            Outcome::Route(r) => Some(r.as_str()),
            _ => None,
        })
        .collect();
    routes.sort_unstable();
    routes.dedup();
    match routes.as_slice() {
        [] => Decision {
            outcome: Outcome::Approve,
            reason: reasons(&|_| true),
        },
        [route] => Decision {
            outcome: Outcome::Route((*route).to_string()),
            reason: reasons(&|o| matches!(o, Outcome::Route(_))),
        },
        many => Decision::require_human(format!(
            "policies disagree on the route: {}",
            many.join(", ")
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(outcome: Outcome, reason: &str) -> Decision {
        Decision {
            outcome,
            reason: reason.into(),
        }
    }

    #[test]
    fn no_decision_requires_a_human() {
        assert_eq!(combine(&[]).outcome, Outcome::RequireHuman);
    }

    #[test]
    fn a_deny_wins_over_everything() {
        let got = combine(&[
            d(Outcome::Approve, "a"),
            d(Outcome::RequireHuman, "b"),
            d(Outcome::Deny, "c"),
        ]);
        assert_eq!(got, d(Outcome::Deny, "c"));
    }

    #[test]
    fn require_human_wins_over_approve_and_route() {
        let got = combine(&[
            d(Outcome::Approve, "a"),
            d(Outcome::Route("x".into()), "r"),
            d(Outcome::RequireHuman, "h"),
        ]);
        assert_eq!(got.outcome, Outcome::RequireHuman);
    }

    #[test]
    fn one_route_and_approvals_take_the_route() {
        let got = combine(&[d(Outcome::Approve, "a"), d(Outcome::Route("x".into()), "r")]);
        assert_eq!(got.outcome, Outcome::Route("x".into()));
    }

    #[test]
    fn different_routes_require_a_human() {
        let got = combine(&[
            d(Outcome::Route("x".into()), "1"),
            d(Outcome::Route("y".into()), "2"),
        ]);
        assert_eq!(got.outcome, Outcome::RequireHuman);
    }
}
