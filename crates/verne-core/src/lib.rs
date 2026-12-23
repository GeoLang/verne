//! The verne inventory model.
//!
//! Everything an adapter needs is public: an adapter is any crate that depends
//! on `verne-core` and implements [`Source`], in this workspace or out of it.
//! There is no registry and no dynamic loading.

mod attribute_rule;
pub mod model;
pub mod report;
mod row_check;
pub mod sidecar;

pub use attribute_rule::{ClassRead, EsriAttributeRule, JudgedAttributeRule, judge_attribute_rule};
pub use model::{Item, ItemKind, Losses, Outcome, SourceDescription, Target, Verdict};
pub use report::{Counts, Report};
pub use row_check::{RowCheck, RowCheckError, UncheckedRule, check_rows, ptolemy_domain};
pub use sidecar::{
    ATTACHMENTS_DIR, Action, AttachmentOp, AttributeRuleType, BreakingRow, COMPOSITE_LOSS,
    DatasetPlan, DeleteAttachment, DeleteFeature, ExtractionLog, FEATURES_DIR, FeatureOp,
    GEOPACKAGE_FILE, LogCounts, LogEntry, MAX_FEATURE_BYTES, NewAttachment, NewAttributeRule,
    NewDataset, NewDomain, NewFeature, NewField, NewRelationship, NewRelationshipMapping,
    NewSchema, NewSubtype, NewTopologyRule, SIDECAR_FILE, Sidecar, TopologyRuleKind, UpdateFeature,
    dataset_file_name, fnv1a, generated_key_loss, safe_file_name,
};

/// A thing verne can read.
///
/// The trait has no write, update or delete method, and takes `&self`
/// throughout, so read-only is a property of the type rather than a promise in
/// a doc comment. Adapters keep their own error type: an inventory that cannot
/// be produced must fail loudly, never come back empty.
pub trait Source {
    type Error: std::error::Error;

    /// What this source is, without listing its contents.
    fn describe(&self) -> SourceDescription;

    /// Everything in the source, with a verdict on each.
    fn inventory(&self) -> Result<Vec<Item>, Self::Error>;
}
