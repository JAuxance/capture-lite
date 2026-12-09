//! Chat automation: auto reply, offline lock, status message, ranked badge.
//!
//! Stub: implemented in its own change.

use serde::{Deserialize, Serialize};

/// Settings of this feature.
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
#[serde(default)]
pub struct Config {}

/// Runtime of this feature on the connection thread.
#[derive(Default)]
pub struct Misc {}

impl super::Feature for Misc {}
