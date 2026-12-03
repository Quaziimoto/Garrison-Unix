// SPDX-License-Identifier: GPL-3.0-or-later
//! The caretaker: a small local model that answers questions about the homelab.
pub mod agent;
pub mod eval;
pub mod investigate;
pub mod model;
pub mod prompt;
pub mod queue;
pub mod records;
pub mod runner;
pub mod scripted;
pub mod toolbox;
pub mod triggers;
pub mod verify;
