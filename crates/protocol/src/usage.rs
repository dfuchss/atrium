//! What the loaded accounts use of the computer.
//!
//! - UI, repeatedly while the tab is open: Tauri command [`CMD_GET_RESOURCE_USAGE`] returns a
//!   `Vec<AccountUsage>`. Accounts that are not loaded are missing.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const CMD_GET_RESOURCE_USAGE: &str = "get_resource_usage";

/// Resources of the web processes of one loaded account. Memory is in bytes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountUsage {
    pub account: Uuid,
    pub memory: u64,
    /// Share of the whole computer, 0 to 100.
    pub cpu_percent: f32,
    /// Change of the memory since shortly after the account was loaded; None until then.
    pub growth: Option<i64>,
    /// The most memory seen since the account was loaded.
    pub peak: u64,
}
