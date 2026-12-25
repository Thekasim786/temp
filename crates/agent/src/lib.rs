//! The agent runtime, without any UI.
//!
//! - [`Workspace`]: the folder an agent works in, and the rules every path it names
//!   must pass.
//! - [`tools`]: what an agent can do there, each call checked before it runs and
//!   answered with a bounded result.
//!
//! - [`policy`]: what an agent may do without asking.
//! - [`session`]: the append-only log every session is rebuilt from.
//! - [`Agent`]: the loop that runs a turn.
//! - [`ask`]: one question to a model, outside any session.

mod compaction;
mod context;
pub mod policy;
pub mod session;
pub mod tools;
mod turn;
mod workspace;

pub use tools::Change;
pub use turn::{Agent, EndpointModel, Host, MAX_STEPS, Model, Reply, TurnEnd, Update, ask};
pub use workspace::Workspace;
