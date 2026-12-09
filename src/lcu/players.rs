//! Tagged players and the games played with them (local database).
//!
//! Stub: implemented in its own change.

use serde::{Deserialize, Serialize};

/// Settings of this feature.
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
#[serde(default)]
pub struct Config {}
