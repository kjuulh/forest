use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::plan::Plan;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageKind {
    Approval,
    Stage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageMove {
    pub component: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageInfo {
    pub id: String,
    pub kind: StageKind,
}

/// All a script sees: no clock, network, environment, files or history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReleaseContext {
    pub organisation: String,
    pub project: String,
    pub environment: String,
    #[serde(default)]
    pub destinations: Vec<String>,
    pub branch: Option<String>,
    pub commit: Option<String>,
    pub source_type: Option<String>,
    pub annotator: Option<String>,
    #[serde(default)]
    pub images: Vec<ImageMove>,
    pub plan: Option<Plan>,
    pub stage: StageInfo,
    #[serde(default)]
    pub routes: Vec<String>,
}

impl ReleaseContext {
    pub fn input_digest(&self) -> String {
        let bytes = serde_json::to_vec(self).expect("a release context serializes");
        hex::encode(Sha256::digest(bytes))
    }
}
