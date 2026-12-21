// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from this repository's tools/nex/mastery.py and matches.py, which come from OpenSmash-Ultimate (see README.md).
//! The game's own rules: what a match report must say, what a match is worth, and where the results are kept.
//!
//! The game says how a match ended (POST /match/played, OpenSmash's runtime/net_results.c) and never a number of points:
//! they are worked out here, by the rules of OpenSmash's runtime/mastery_tag.h and net_mastery_tag.c, so that the points
//! the game shows after a match are the ones counted.

pub mod online;
pub mod report;
pub mod results;

pub use online::Conduct;
pub use report::{fighter_name, Mode, Report};
pub use results::{Answer, Fought, Points, Results, Settled};
