//! CloneCraft core: the shared domain model every other crate is wired through.
//!
//! Nothing in this crate performs I/O beyond reading and writing the small
//! files its types own (contracts, drift logs, rules). Networking lives in
//! `clonecraft-capture`, HTTP serving in `clonecraft-replay`, database reading
//! in `clonecraft-db`, and the live loop in `clonecraft-sync`.

pub mod contract;
pub mod diff;
pub mod events;
pub mod mask;
pub mod template;
pub mod types;
pub mod util;

pub use contract::{Contract, SharedContract};
pub use diff::{diff_contracts, ContractDiff, EndpointChange, ChangedEndpoint};
pub use events::{DriftEvent, DriftEventKind, DriftLog};
pub use mask::MaskRules;
pub use template::{learn_templates, PathTemplate, TemplateTable};
pub use types::{BodyKind, Endpoint, SafetyPolicy};
