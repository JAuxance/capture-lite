//! Respawn countdown during games (Live Client Data API).
//!
//! Stub: implemented in its own change.

use serde::{Deserialize, Serialize};

/// Settings of this feature.
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
#[serde(default)]
pub struct Config {}

/// Runtime of this feature on the connection thread.
#[derive(Default)]
pub struct Respawn {}

impl super::Feature for Respawn {}
