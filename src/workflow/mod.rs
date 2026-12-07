//! Project workflows: graphs of steps a project defines and the lifecycle
//! engine runs.
//!
//! The engine owns the run: it decides which step comes next, records every
//! transition and stops for people when a step needs them. A project owns
//! the graph: its steps, their agents and contracts, and the edges between
//! them. An agent owns the work inside one step, and reports how it ended.
//!
//! - [`model`]: the graph a workflow version stores.
//! - [`validate`]: what keeps a graph from being published.
//! - [`predicate`]: the conditions on a condition step's branches.
//! - [`plan`]: the transitions, without IO.
//! - [`builtin`]: the Default workflow, the daemon's own pipeline.

pub mod builtin;
pub mod model;
pub mod plan;
pub mod predicate;
pub mod records;
pub mod validate;
