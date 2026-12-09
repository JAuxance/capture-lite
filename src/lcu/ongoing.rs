//! Ongoing game: every player's rank, history, stats and premades.
//!
//! Stub: implemented in its own change.

use serde::{Deserialize, Serialize};

/// Settings of this feature.
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
#[serde(default)]
pub struct Config {}

/// Runtime of this feature on the connection thread.
#[derive(Default)]
pub struct Ongoing {}

impl super::Feature for Ongoing {}
