//! Push a verne sidecar into a running ptolemy.
//!
//! A thin client, on purpose. Every request body is a struct out of
//! `verne_core::sidecar` serialised as it stands, so there is no place for the
//! sidecar's shape and ptolemy's to drift apart without the compiler noticing.
//! Five bodies are not. A subtype's `domain_assignments`, a relationship class's
//! two sides and a topology rule's datasets name ptolemy rows by id, and no id
//! exists until the load is running. An attachment's bytes are a file beside the
//! sidecar, and the upload route wants them base64ed into the body. A dataset's
//! drawing info is the source's own document, and ptolemy's symbol is free-form
//! JSON, so it goes up wrapped in the tag that says what format it is in. Those
//! are the only five places a body is built rather than sent, and they are named
//! as such.
//!
//! No GDAL: the sidecar is JSON, the features are JSON lines beside it, and the
//! attachments are plain files. Loading needs nothing that read the source.
//!
//! # Order and authorisation
//!
//! Datasets first, each with its domains, its schema, its symbology, its
//! subtypes and a branch, because a dataset with no branch cannot be committed
//! to and its features have nowhere to go. Then the topology check, the
//! features, the relationship classes, which name two datasets, and the
//! attachments, each of which hangs off a feature on a branch. The attribute
//! rules and the topology rules come last: a calculation rule would recompute
//! the values of every feature committed after it.
//!
//! ptolemy grants the creator of a dataset an admin row on it and enforces a
//! write ladder on every mutating route thereafter, so the loader has to create
//! the datasets itself: a loader pointed at somebody else's dataset would need
//! a grant it has no way to mint.

mod check;
mod project;

use std::collections::BTreeMap;
use std::io::BufRead;
use std::path::Path;
use std::time::Duration;

use serde::Serialize;
use uuid::Uuid;
use verne_core::sidecar::{
    AttachmentOp, BreakingRow, DatasetPlan, FeatureOp, MAX_FEATURE_BYTES, NewAttachment,
    NewRelationship, NewSchema, NewSubtype, NewTopologyRule, Sidecar, TopologyRuleKind,
};

use check::row_lines;
pub use check::{DroppedTopologyRule, log_refused_rows};

/// Prefix every ptolemy route shares.
const API: &str = "/api/v1";

/// The branch a load commits its features to. ptolemy creates no branch with a
/// dataset, so this is the first one the dataset has.
const BRANCH: &str = "main";

/// What the one symbology rule a load creates is called, and the tag inside it
/// that says which format the document is in. One name for both, because the
/// rule holds exactly one kind of thing: the source's own drawing rules,
/// untouched. Whatever comes to read them looks for this tag.
const ESRI_DRAWING_INFO: &str = "esri-drawing-info";

/// How many features go in one commit. The batch is also flushed when the next
/// feature would take it past [`MAX_FEATURE_BYTES`], which is what stops a
/// table of large polygons building a body ptolemy refuses; on a table of
/// points this is what keeps the number of commits down.
const BATCH_FEATURES: usize = 500;

const PAYLOAD_TOO_LARGE: u16 = 413;

// ptolemy refuses a feature attachment whose JSON body is longer
const MAX_UPLOAD_BODY: usize = 32 * 1024 * 1024;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
// reqwest's blocking client stops a request at 30 seconds in total unless told otherwise
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("{0} is not a URL ptolemy could be at: {1}")]
    BadUrl(String, String),
    #[error("cannot reach ptolemy: {0}")]
    Unreachable(#[from] reqwest::Error),
    #[error("ptolemy refused {method} {route} with {status}: {body}")]
    Refused {
        method: &'static str,
        route: String,
        status: u16,
        body: String,
    },
    #[error("ptolemy answered {route} with {body}, which carries no id")]
    NoId { route: String, body: String },
    #[error(
        "subtype \"{subtype}\" assigns {field} the domain {domain}, which is not one of the domains on {dataset}"
    )]
    UnknownDomain {
        dataset: String,
        subtype: String,
        field: String,
        domain: String,
    },
    #[error(
        "relationship class {class} names the dataset {dataset}, which the sidecar does not create"
    )]
    UnknownDataset { class: String, dataset: String },
    #[error("cannot read {path}: {source}")]
    Read {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("{path} line {line} is not a feature: {message}")]
    BadFeature {
        path: String,
        line: usize,
        message: String,
    },
    #[error(
        "the attachment \"{name}\" belongs to the dataset {dataset}, which the sidecar does not create"
    )]
    UnknownAttachmentDataset { name: String, dataset: String },
    #[error(
        "the attachment {name} on the feature {feature} is {file_bytes} bytes and its upload is {body_bytes}, over ptolemy's limit of {MAX_UPLOAD_BODY}"
    )]
    AttachmentTooLarge {
        name: String,
        feature: String,
        file_bytes: usize,
        body_bytes: usize,
    },
    #[error("ptolemy answered {route} with {body}, which verne could not read")]
    BadAnswer { route: String, body: String },
    #[error(
        "the delta has no saved ptolemy id for the dataset {name}. Run a full load of the full extraction, then extract the delta again with --since"
    )]
    MissingDatasetId { name: String },
    #[error("the dataset {name} has no \"main\" branch, so the delta has nowhere to be committed")]
    MissingBranch { name: String },
    #[error(
        "the extraction has {} rows that break their dataset's rules, so nothing was sent to ptolemy. Fix them in ArcGIS and extract again:\n{}",
        .0.len(),
        row_lines(.0)
    )]
    BreakingRows(Vec<BreakingRow>),
    #[error(
        "ptolemy's check found {} violations, so no feature was committed:\n{}",
        .0.len(),
        row_lines(.0)
    )]
    CheckRefused(Vec<BreakingRow>),
    #[error(
        "ptolemy refused the delta's check with 403: {body}. A delta needs a tool token with the scopes ptolemy:read, ptolemy:write and ptolemy:arcgis-delta"
    )]
    MissingDeltaScope { body: String },
    #[error(
        "a rule of the topology {topology} names the dataset {dataset}, which the sidecar does not create"
    )]
    UnknownTopologyDataset { topology: String, dataset: String },
    #[error("ptolemy's check answered a violation on the branch {0}, which the load did not send")]
    UnknownCheckBranch(String),
    #[error(
        "the attribute rule \"{rule}\" of {dataset} is not Arcade ptolemy can parse: {message}"
    )]
    BadExpression {
        dataset: String,
        rule: String,
        message: String,
    },
    #[error(
        "these attribute rules read another dataset, which ptolemy allows only when both are in one project. Load with --project <uuid>, which attaches every dataset to that project and makes it private:\n{}",
        .0.join("\n")
    )]
    RulesNeedProject(Vec<String>),
    #[error("a delta creates no dataset, so it takes no --project")]
    ProjectOnDelta,
}

/// What a load created, keyed by the names the sidecar used.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Loaded {
    /// Dataset name to the id ptolemy gave it.
    pub datasets: BTreeMap<String, String>,
    /// Dataset name to how many fields its schema carries. A dataset whose
    /// source table had no fields gets no schema and is not in here.
    pub schemas: BTreeMap<String, usize>,
    /// `(dataset, domain)` to the id ptolemy gave that domain. A geodatabase
    /// domain two datasets use is two rows here, as it is two rows there.
    pub domains: BTreeMap<(String, String), String>,
    /// `(dataset, subtype)` to its id.
    pub subtypes: BTreeMap<(String, String), String>,
    /// Relationship class name to its id.
    pub relationships: BTreeMap<String, String>,
    /// Dataset name to the id of the symbology rule its drawing info became. A
    /// dataset whose source said nothing about drawing is not in here.
    pub symbology: BTreeMap<String, String>,
    /// Dataset name to the id of the branch its features were committed to.
    pub branches: BTreeMap<String, String>,
    /// Dataset name to how many features were committed, and in how many
    /// commits. A dataset whose table was empty is not in here.
    pub features: BTreeMap<String, Committed>,
    /// Attachment name to its id, one per blob that reached its feature.
    pub attachments: BTreeMap<String, String>,
    /// What the attachment operations came to, which is only interesting on a
    /// delta: a full load's are all uploads and are in `attachments`.
    pub attachment_ops: AttachmentOps,
    pub attribute_rules: BTreeMap<(String, String), String>,
    pub topology_rules: Vec<String>,
    pub dropped_topology_rules: Vec<DroppedTopologyRule>,
}

/// What a sidecar's attachment operations came to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttachmentOps {
    pub added: usize,
    pub replaced: usize,
    pub deleted: usize,
    /// The operations that were not applied as asked, each with the reason and
    /// what was done instead: one name matching two attachments on a feature or
    /// none, and bytes too large for ptolemy. The caller prints these.
    pub unmatched: Vec<String>,
}

/// What one dataset's features cost to load.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Committed {
    pub features: usize,
    pub commits: usize,
}

impl Loaded {
    pub fn sentence(&self) -> String {
        format!(
            "{} datasets, {} schemas, {} domains, {} subtypes, {} relationship classes, \
             {} symbology rules, {} features in {} commits, {} attachments, \
             {} attribute rules, {} topology rules.",
            self.datasets.len(),
            self.schemas.len(),
            self.domains.len(),
            self.subtypes.len(),
            self.relationships.len(),
            self.symbology.len(),
            self.features
                .values()
                .map(|held| held.features)
                .sum::<usize>(),
            self.features
                .values()
                .map(|held| held.commits)
                .sum::<usize>(),
            self.attachments.len(),
            self.attribute_rules.len(),
            self.topology_rules.len()
        )
    }

    /// How many field aliases the load carried, which is the part of a schema
    /// with nowhere else in the platform to go.
    pub fn aliases(sidecar: &Sidecar) -> usize {
        sidecar
            .datasets
            .iter()
            .flat_map(|plan| plan.schema.fields.iter())
            .filter(|field| field.alias.is_some())
            .count()
    }
}

pub struct Loader {
    client: reqwest::blocking::Client,
    /// The base URL with no trailing slash, so a route can be appended as-is.
    base: String,
    token: String,
    project: Option<Uuid>,
}

impl Loader {
    /// `base` is the root ptolemy is served at, such as `http://localhost:3000`.
    /// The token is a bearer token with a role that may write.
    pub fn new(base: &str, token: &str) -> Result<Self, LoadError> {
        let base = base.trim_end_matches('/').to_string();
        if !base.starts_with("http://") && !base.starts_with("https://") {
            return Err(LoadError::BadUrl(
                base,
                "expected http:// or https://".into(),
            ));
        }
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(LoadError::Unreachable)?;
        Ok(Loader {
            client,
            base,
            token: token.to_string(),
            project: None,
        })
    }

    pub fn into_project(self, project: Uuid) -> Self {
        Loader {
            project: Some(project),
            ..self
        }
    }

    /// Create everything in the sidecar, in the order ptolemy needs it.
    ///
    /// `directory` is the extraction the sidecar came out of: the feature files
    /// and the attachment blobs are named relative to it.
    ///
    /// There is no rollback: a load that fails part way leaves what it already
    /// created, and the error names the route that refused it. Undoing it is a
    /// matter for whoever holds the admin rows the load minted.
    pub fn load(&self, sidecar: &Sidecar, directory: &Path) -> Result<Loaded, LoadError> {
        if !sidecar.breaking_rows.is_empty() {
            return Err(LoadError::BreakingRows(sidecar.breaking_rows.clone()));
        }
        if sidecar.incremental {
            return self.load_incremental(sidecar, directory);
        }
        let needing_project = project::rules_reading_other_datasets(sidecar)?;
        if self.project.is_none() && !needing_project.is_empty() {
            return Err(LoadError::RulesNeedProject(needing_project));
        }
        let mut loaded = Loaded::default();
        for plan in &sidecar.datasets {
            let id = self.create_dataset(plan)?;
            if let Some(project_id) = self.project {
                self.put(
                    &format!("{API}/datasets/{id}/project"),
                    &AttachProjectBody { project_id },
                )?;
            }
            loaded
                .datasets
                .insert(plan.dataset.name.clone(), id.clone());
            // ptolemy refuses a schema whose field names a domain the dataset does not have
            self.create_domains(plan, &id, &mut loaded)?;
            if self.set_schema(&id, &plan.schema)? {
                loaded
                    .schemas
                    .insert(plan.dataset.name.clone(), plan.schema.fields.len());
            }
            if let Some(rule) = self.create_symbology(plan, &id)? {
                loaded.symbology.insert(plan.dataset.name.clone(), rule);
            }
            // ptolemy fills a new feature's default subtype only once the subtypes exist
            let mut subtypes: Vec<&NewSubtype> = plan.subtypes.iter().collect();
            // ptolemy refuses a dataset's first subtype unless it is the default
            subtypes.sort_by_key(|subtype| !subtype.is_default);
            for subtype in subtypes {
                let created = self.create_subtype(plan, &id, subtype, &loaded)?;
                loaded
                    .subtypes
                    .insert((plan.dataset.name.clone(), subtype.name.clone()), created);
            }
            let branch = self.create_branch(plan, &id)?;
            loaded.branches.insert(plan.dataset.name.clone(), branch);
        }
        let checked = self.check_topology_rules(sidecar, directory, &loaded)?;
        for plan in &sidecar.datasets {
            self.commit_features(plan, directory, CalculationRules::Run, &mut loaded)?;
        }
        for class in &sidecar.relationships {
            let id = self.create_relationship(class, &loaded)?;
            loaded.relationships.insert(class.name.clone(), id);
        }
        self.apply_attachments(sidecar, directory, &mut loaded)?;
        for plan in &sidecar.datasets {
            self.create_attribute_rules(plan, &mut loaded)?;
        }
        for rule in checked.passed {
            let id = self.create_topology_rule(rule, &loaded)?;
            loaded.topology_rules.push(id);
        }
        loaded.dropped_topology_rules = checked.dropped;
        Ok(loaded)
    }

    /// Commit a delta onto what a full load created. Nothing is created here:
    /// the datasets, schemas, domains, subtypes and relationship classes were
    /// made by the first load, and making them again would either collide or
    /// fork a second copy of the data. Each dataset is found by the id the full
    /// load saved and the ops go onto its "main" branch, which is the one
    /// [`Self::load`] created.
    ///
    /// The attachments are the exception: a delta carries the ones the source
    /// says were added, replaced or deleted, and those are applied after the
    /// features, because an attachment added in the same window as the feature
    /// it hangs off has nowhere to go until that feature is committed.
    ///
    /// The symbology is not re-sent. A delta is feature operations, the style
    /// the full load created stands, and a delta's sidecar carries no drawing
    /// info to send in any case.
    fn load_incremental(&self, sidecar: &Sidecar, directory: &Path) -> Result<Loaded, LoadError> {
        if self.project.is_some() {
            return Err(LoadError::ProjectOnDelta);
        }
        let mut loaded = Loaded::default();
        for plan in &sidecar.datasets {
            let name = plan.dataset.name.clone();
            let Some(dataset) = sidecar.ptolemy_dataset_ids.get(&name) else {
                return Err(LoadError::MissingDatasetId { name });
            };
            loaded.datasets.insert(name, dataset.clone());
        }
        for (name, dataset) in &loaded.datasets {
            let branches = self.get(&format!("{API}/datasets/{dataset}/branches"))?;
            let branch = branches
                .as_array()
                .into_iter()
                .flatten()
                .find(|row| row["name"] == BRANCH)
                .and_then(|row| row["id"].as_str())
                .ok_or_else(|| LoadError::MissingBranch { name: name.clone() })?;
            loaded.branches.insert(name.clone(), branch.to_string());
        }
        let plans = self.changed_covering_first(sidecar, directory, &loaded)?;
        self.check_delta(&plans, directory, &loaded)?;
        for plan in plans {
            self.commit_features(plan, directory, CalculationRules::Skip, &mut loaded)?;
        }
        self.apply_attachments(sidecar, directory, &mut loaded)?;
        Ok(loaded)
    }

    fn apply_attachments(
        &self,
        sidecar: &Sidecar,
        directory: &Path,
        loaded: &mut Loaded,
    ) -> Result<(), LoadError> {
        for op in &sidecar.attachments {
            match self.apply_attachment(op, directory, loaded) {
                Err(error @ LoadError::AttachmentTooLarge { .. }) => {
                    loaded.attachment_ops.unmatched.push(format!(
                        "{error}, so it was not sent and any copy loaded earlier was kept"
                    ));
                }
                Err(LoadError::Refused {
                    status: PAYLOAD_TOO_LARGE,
                    body,
                    ..
                }) => loaded.attachment_ops.unmatched.push(format!(
                    "ptolemy refused {} on the feature {} as too large ({body}), so it was not stored and any copy loaded earlier was kept",
                    op.name(),
                    op.feature_id()
                )),
                applied => applied?,
            }
        }
        Ok(())
    }

    fn apply_attachment(
        &self,
        op: &AttachmentOp,
        directory: &Path,
        loaded: &mut Loaded,
    ) -> Result<(), LoadError> {
        let branch = self.attachment_branch(loaded, op)?;
        match op {
            AttachmentOp::Add(attachment) => {
                let id = self.upload_attachment(attachment, &branch, directory)?;
                loaded.attachments.insert(attachment.name.clone(), id);
                loaded.attachment_ops.added += 1;
            }
            AttachmentOp::Update(attachment) => {
                let held =
                    self.held_attachment(&branch, &attachment.feature_id, &attachment.name)?;
                if let Held::Many(count) = held {
                    loaded.attachment_ops.unmatched.push(refuse(
                        "replaced",
                        &attachment.name,
                        &attachment.feature_id,
                        count,
                    ));
                    return Ok(());
                }
                let id = self.upload_attachment(attachment, &branch, directory)?;
                match held {
                    Held::One(replaced) => {
                        self.delete(&format!("{API}/attachments/{replaced}"))?;
                    }
                    _ => loaded.attachment_ops.unmatched.push(format!(
                        "no attachment named {} on the feature {}, so the new bytes went up as a first copy rather than replacing one",
                        attachment.name, attachment.feature_id
                    )),
                }
                loaded.attachments.insert(attachment.name.clone(), id);
                loaded.attachment_ops.replaced += 1;
            }
            AttachmentOp::Delete(delete) => {
                match self.held_attachment(&branch, &delete.feature_id, &delete.name)? {
                    Held::One(id) => {
                        self.delete(&format!("{API}/attachments/{id}"))?;
                        loaded.attachment_ops.deleted += 1;
                    }
                    Held::None => loaded.attachment_ops.unmatched.push(format!(
                        "no attachment named {} on the feature {}, so there was nothing to delete",
                        delete.name, delete.feature_id
                    )),
                    Held::Many(count) => loaded.attachment_ops.unmatched.push(refuse(
                        "deleted",
                        &delete.name,
                        &delete.feature_id,
                        count,
                    )),
                }
            }
        }
        Ok(())
    }

    /// The branch the operation's dataset was loaded onto.
    fn attachment_branch(&self, loaded: &Loaded, op: &AttachmentOp) -> Result<String, LoadError> {
        loaded.branches.get(op.dataset()).cloned().ok_or_else(|| {
            LoadError::UnknownAttachmentDataset {
                name: op.name().to_string(),
                dataset: op.dataset().to_string(),
            }
        })
    }

    /// Which attachment of `feature` is the one called `name`, out of what
    /// ptolemy lists on it.
    fn held_attachment(&self, branch: &str, feature: &str, name: &str) -> Result<Held, LoadError> {
        let route = format!("{API}/branches/{branch}/features/{feature}/attachments");
        let listed = self.get(&route)?;
        let matching: Vec<String> = listed
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter(|held| held.get("name").and_then(serde_json::Value::as_str) == Some(name))
            .filter_map(|held| {
                held.get("id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            })
            .collect();
        Ok(match matching.len() {
            0 => Held::None,
            1 => Held::One(matching[0].clone()),
            count => Held::Many(count),
        })
    }

    fn create_dataset(&self, plan: &DatasetPlan) -> Result<String, LoadError> {
        let route = format!("{API}/datasets");
        // the response is the whole dataset, not just its id
        let body = self.post(&route, &plan.dataset)?;
        id_of(&route, &body)
    }

    /// The dataset's columns, aliases included. Answers whether one was sent: a
    /// table with no fields has no schema to set, and an empty one would only
    /// record that ptolemy should validate nothing.
    fn set_schema(&self, dataset_id: &str, schema: &NewSchema) -> Result<bool, LoadError> {
        if schema.is_empty() {
            return Ok(false);
        }
        self.put(&format!("{API}/datasets/{dataset_id}/schema"), schema)?;
        Ok(true)
    }

    /// The source's own drawing rules as one symbology rule, or `None` where
    /// the source said nothing about drawing.
    ///
    /// The document goes up as it came off the source, wrapped in the tag that
    /// says which format it is in: ptolemy's `symbol` is free-form JSON and
    /// stores whatever it is handed, so nothing here has to understand an Esri
    /// symbol to carry one. One rule per dataset, at priority 0, because the
    /// document is the source's whole answer about drawing and there is nothing
    /// to order it against.
    fn create_symbology(
        &self,
        plan: &DatasetPlan,
        dataset_id: &str,
    ) -> Result<Option<String>, LoadError> {
        let Some(drawing_info) = &plan.drawing_info else {
            return Ok(None);
        };
        let route = format!("{API}/datasets/{dataset_id}/symbology");
        let body = self.post(
            &route,
            &SymbologyBody {
                name: ESRI_DRAWING_INFO,
                symbol: serde_json::json!({
                    "format": ESRI_DRAWING_INFO,
                    "drawingInfo": drawing_info,
                }),
                priority: 0,
            },
        )?;
        id_of(&route, &body).map(Some)
    }

    /// The dataset's first branch. ptolemy creates none with a dataset, and a
    /// dataset with no branch has nowhere to hold a feature.
    fn create_branch(&self, plan: &DatasetPlan, dataset_id: &str) -> Result<String, LoadError> {
        let route = format!("{API}/datasets/{dataset_id}/branches");
        let body = self.post(
            &route,
            &BranchBody {
                name: BRANCH,
                created_by: &plan.dataset.created_by,
            },
        )?;
        id_of(&route, &body)
    }

    fn commit_features(
        &self,
        plan: &DatasetPlan,
        directory: &Path,
        calculation_rules: CalculationRules,
        loaded: &mut Loaded,
    ) -> Result<(), LoadError> {
        let route = format!(
            "{API}/branches/{}/commit",
            loaded.branches[&plan.dataset.name]
        );
        let committed = send_batches(plan, directory, |features| {
            self.post(
                &route,
                &CommitBody {
                    message: &format!(
                        "verne: {} operation{} of {}",
                        features.len(),
                        if features.len() == 1 { "" } else { "s" },
                        plan.source_table
                    ),
                    author: &plan.dataset.created_by,
                    operations: features,
                    skip_calculation_rules: calculation_rules == CalculationRules::Skip,
                },
            )
            .map(drop)
        })?;
        if committed.features > 0 {
            loaded.features.insert(plan.dataset.name.clone(), committed);
        }
        Ok(())
    }

    /// One blob, base64 into the upload route. The only body built out of a
    /// file rather than out of the sidecar: the bytes are too big to keep in
    /// a document meant to be read.
    fn upload_attachment(
        &self,
        attachment: &NewAttachment,
        branch: &str,
        directory: &Path,
    ) -> Result<String, LoadError> {
        let path = directory.join(&attachment.file);
        let bytes = std::fs::read(&path).map_err(|source| LoadError::Read {
            path: path.display().to_string(),
            source,
        })?;
        let route = format!(
            "{API}/branches/{branch}/features/{}/attachments",
            attachment.feature_id
        );
        let body = json_body(&UploadBody {
            name: &attachment.name,
            content_type: attachment.content_type.as_deref(),
            data: base64(&bytes),
            metadata: &attachment.metadata,
            created_by: &attachment.created_by,
        });
        if body.len() > MAX_UPLOAD_BODY {
            return Err(LoadError::AttachmentTooLarge {
                name: attachment.name.clone(),
                feature: attachment.feature_id.clone(),
                file_bytes: bytes.len(),
                body_bytes: body.len(),
            });
        }
        id_of(&route, &self.post_json(&route, body)?)
    }

    fn create_domains(
        &self,
        plan: &DatasetPlan,
        dataset_id: &str,
        loaded: &mut Loaded,
    ) -> Result<(), LoadError> {
        for domain in &plan.domains {
            let route = format!("{API}/datasets/{dataset_id}/domains");
            let body = self.post(&route, domain)?;
            loaded.domains.insert(
                (plan.dataset.name.clone(), domain.name.clone()),
                id_of(&route, &body)?,
            );
        }
        Ok(())
    }

    fn create_subtype(
        &self,
        plan: &DatasetPlan,
        dataset_id: &str,
        subtype: &NewSubtype,
        loaded: &Loaded,
    ) -> Result<String, LoadError> {
        let mut assignments = serde_json::Map::new();
        for (field, domain) in &subtype.domain_assignments {
            let key = (plan.dataset.name.clone(), domain.clone());
            let id = loaded
                .domains
                .get(&key)
                .ok_or_else(|| LoadError::UnknownDomain {
                    dataset: plan.dataset.name.clone(),
                    subtype: subtype.name.clone(),
                    field: field.clone(),
                    domain: domain.clone(),
                })?;
            assignments.insert(field.clone(), serde_json::Value::String(id.clone()));
        }
        let route = format!("{API}/datasets/{dataset_id}/subtypes");
        let body = self.post(
            &route,
            &SubtypeBody {
                subtype_field: &subtype.subtype_field,
                name: &subtype.name,
                code: subtype.code,
                is_default: subtype.is_default,
                default_values: &subtype.default_values,
                domain_assignments: assignments,
            },
        )?;
        id_of(&route, &body)
    }

    fn create_relationship(
        &self,
        class: &NewRelationship,
        loaded: &Loaded,
    ) -> Result<String, LoadError> {
        let origin = dataset_id(loaded, class, &class.origin_dataset)?;
        let destination = dataset_id(loaded, class, &class.destination_dataset)?;
        let mapping = match &class.mapping {
            Some(mapping) => Some(RelationshipMappingBody {
                dataset_id: dataset_id(loaded, class, &mapping.dataset)?,
                destination_primary_key: &mapping.destination_primary_key,
                destination_foreign_key: &mapping.destination_foreign_key,
            }),
            None => None,
        };
        // the class names both sides in the body; the dataset in the path is
        // ignored, and the origin is the one the caller is answerable for
        let route = format!("{API}/datasets/{origin}/relationships");
        let body = self.post(
            &route,
            &RelationshipBody {
                name: &class.name,
                origin_dataset_id: origin,
                destination_dataset_id: destination,
                origin_primary_key: &class.origin_primary_key,
                origin_foreign_key: &class.origin_foreign_key,
                mapping,
                cardinality: &class.cardinality,
                forward_label: &class.forward_label,
                backward_label: &class.backward_label,
                is_composite: class.is_composite,
            },
        )?;
        id_of(&route, &body)
    }

    fn create_attribute_rules(
        &self,
        plan: &DatasetPlan,
        loaded: &mut Loaded,
    ) -> Result<(), LoadError> {
        let name = &plan.dataset.name;
        let route = format!("{API}/datasets/{}/attribute-rules", loaded.datasets[name]);
        for rule in &plan.attribute_rules {
            let body = self.post(&route, rule)?;
            loaded
                .attribute_rules
                .insert((name.clone(), rule.name.clone()), id_of(&route, &body)?);
        }
        Ok(())
    }

    fn create_topology_rule(
        &self,
        rule: &NewTopologyRule,
        loaded: &Loaded,
    ) -> Result<String, LoadError> {
        let dataset = topology_dataset_id(loaded, rule, &rule.dataset)?;
        let route = format!("{API}/datasets/{dataset}/topology-rules");
        let body = self.post(&route, &TopologyRuleBody::of(rule, loaded)?)?;
        id_of(&route, &body)
    }

    /// A DELETE, which only an attachment operation makes: ptolemy has no route
    /// that changes an attachment, so replacing one is uploading the new bytes
    /// and deleting the old copy.
    fn delete(&self, route: &str) -> Result<(), LoadError> {
        let url = format!("{}{route}", self.base);
        let response = self.client.delete(url).bearer_auth(&self.token).send()?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        Err(LoadError::Refused {
            method: "DELETE",
            route: route.to_string(),
            status: status.as_u16(),
            body: response.text()?,
        })
    }

    fn post<T: Serialize>(&self, route: &str, body: &T) -> Result<serde_json::Value, LoadError> {
        self.post_json(route, json_body(body))
    }

    fn post_json(&self, route: &str, body: Vec<u8>) -> Result<serde_json::Value, LoadError> {
        let text = self.send(Method::Post, route, body)?;
        serde_json::from_str(&text).map_err(|_| LoadError::NoId {
            route: route.to_string(),
            body: text,
        })
    }

    /// A PUT answers with a status and nothing else, so unlike [`Self::post`]
    /// there is no body to read an id out of.
    fn put<T: Serialize>(&self, route: &str, body: &T) -> Result<(), LoadError> {
        self.send(Method::Put, route, json_body(body)).map(drop)
    }

    /// A read, which only the incremental path makes: a full load creates
    /// everything itself and never has to ask what is already there.
    fn get(&self, route: &str) -> Result<serde_json::Value, LoadError> {
        let url = format!("{}{route}", self.base);
        let response = self.client.get(url).bearer_auth(&self.token).send()?;
        let status = response.status();
        let text = response.text()?;
        if !status.is_success() {
            return Err(LoadError::Refused {
                method: "GET",
                route: route.to_string(),
                status: status.as_u16(),
                body: text,
            });
        }
        serde_json::from_str(&text).map_err(|_| LoadError::BadAnswer {
            route: route.to_string(),
            body: text,
        })
    }

    fn send(&self, method: Method, route: &str, body: Vec<u8>) -> Result<String, LoadError> {
        let url = format!("{}{route}", self.base);
        let request = match method {
            Method::Post => self.client.post(url),
            Method::Put => self.client.put(url),
        };
        let response = request
            .bearer_auth(&self.token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()?;
        let status = response.status();
        let text = response.text()?;
        if status.is_success() {
            return Ok(text);
        }
        Err(LoadError::Refused {
            method: method.name(),
            route: route.to_string(),
            status: status.as_u16(),
            body: text,
        })
    }
}

struct FeatureLine {
    operation: FeatureOp,
    bytes: usize,
}

type FeatureLines = Box<dyn Iterator<Item = Result<FeatureLine, LoadError>>>;

fn feature_lines(plan: &DatasetPlan, directory: &Path) -> Result<FeatureLines, LoadError> {
    let Some(relative) = plan.features.clone() else {
        return Ok(Box::new(std::iter::empty()));
    };
    let path = directory.join(&relative);
    let shown_path = path.display().to_string();
    let unreadable = move |source| LoadError::Read {
        path: shown_path.clone(),
        source,
    };
    let file = std::fs::File::open(&path).map_err(&unreadable)?;
    let lines = std::io::BufReader::new(file).lines().enumerate();
    Ok(Box::new(lines.filter_map(move |(index, line)| {
        let line = match line {
            Ok(line) => line,
            Err(source) => return Some(Err(unreadable(source))),
        };
        if line.trim().is_empty() {
            return None;
        }
        let parsed = serde_json::from_str(&line)
            .map(|operation| FeatureLine {
                operation,
                bytes: line.len(),
            })
            .map_err(|error| LoadError::BadFeature {
                path: relative.clone(),
                line: index + 1,
                message: error.to_string(),
            });
        Some(parsed)
    })))
}

/// The dataset's features, in batches. Read a line at a time rather than
/// held in memory: a real geodatabase table is bigger than the process
/// should be, and the file is written one insert operation per line so
/// that reading it that way is possible.
fn send_batches(
    plan: &DatasetPlan,
    directory: &Path,
    mut send: impl FnMut(&[FeatureOp]) -> Result<(), LoadError>,
) -> Result<Committed, LoadError> {
    let mut committed = Committed::default();
    let mut batch: Vec<FeatureOp> = Vec::new();
    let mut bytes = 0usize;
    for line in feature_lines(plan, directory)? {
        let line = line?;
        // flushed before the feature goes in, not after: a batch that is
        // already at the limit and then takes one more line is the body
        // ptolemy refuses
        if !batch.is_empty()
            && (batch.len() >= BATCH_FEATURES || bytes + line.bytes > MAX_FEATURE_BYTES)
        {
            send(&batch)?;
            committed.features += batch.len();
            committed.commits += 1;
            batch.clear();
            bytes = 0;
        }
        bytes += line.bytes;
        batch.push(line.operation);
    }
    if !batch.is_empty() {
        send(&batch)?;
        committed.features += batch.len();
        committed.commits += 1;
    }
    Ok(committed)
}

/// Which loaded attachment an operation is about, out of the ones ptolemy lists
/// on the feature under that name.
enum Held {
    None,
    One(String),
    Many(usize),
}

/// Why an operation the loader would have had to guess at was not applied.
fn refuse(verb: &str, name: &str, feature: &str, count: usize) -> String {
    format!(
        "{count} attachments on the feature {feature} are called {name}, so which of them the source {verb} cannot be told and none was touched"
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CalculationRules {
    Run,
    Skip,
}

#[derive(Clone, Copy)]
enum Method {
    Post,
    Put,
}

impl Method {
    fn name(self) -> &'static str {
        match self {
            Method::Post => "POST",
            Method::Put => "PUT",
        }
    }
}

fn json_body<T: Serialize>(body: &T) -> Vec<u8> {
    serde_json::to_vec(body).expect("a request body has only serialisable values")
}

fn id_of(route: &str, body: &serde_json::Value) -> Result<String, LoadError> {
    body.get("id")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| LoadError::NoId {
            route: route.to_string(),
            body: body.to_string(),
        })
}

fn dataset_id<'a>(
    loaded: &'a Loaded,
    class: &NewRelationship,
    name: &str,
) -> Result<&'a str, LoadError> {
    loaded
        .datasets
        .get(name)
        .map(String::as_str)
        .ok_or_else(|| LoadError::UnknownDataset {
            class: class.name.clone(),
            dataset: name.to_string(),
        })
}

fn topology_dataset_id<'a>(
    loaded: &'a Loaded,
    rule: &NewTopologyRule,
    name: &str,
) -> Result<&'a str, LoadError> {
    loaded
        .datasets
        .get(name)
        .map(String::as_str)
        .ok_or_else(|| LoadError::UnknownTopologyDataset {
            topology: rule.topology.clone(),
            dataset: name.to_string(),
        })
}

#[derive(Serialize)]
struct AttachProjectBody {
    project_id: Uuid,
}

#[derive(Serialize)]
struct TopologyRuleBody<'a> {
    rule: TopologyRuleKind,
    subtype_code: Option<i32>,
    covering_dataset_id: Option<&'a str>,
    covering_subtype_code: Option<i32>,
    tolerance: f64,
    tolerance_srid: Option<i32>,
    tolerance_crs_wkt: Option<&'a str>,
}

impl<'a> TopologyRuleBody<'a> {
    fn of(rule: &'a NewTopologyRule, loaded: &'a Loaded) -> Result<Self, LoadError> {
        Ok(TopologyRuleBody {
            rule: rule.rule,
            subtype_code: rule.subtype_code,
            covering_dataset_id: rule
                .covering_dataset
                .as_deref()
                .map(|covering| topology_dataset_id(loaded, rule, covering))
                .transpose()?,
            covering_subtype_code: rule.covering_subtype_code,
            tolerance: rule.tolerance,
            tolerance_srid: rule.tolerance_srid,
            tolerance_crs_wkt: rule.tolerance_crs_wkt.as_deref(),
        })
    }
}

/// `POST /api/v1/datasets/{id}/subtypes`: the sidecar's subtype with the domain
/// names swapped for the ids their domains came back with. The one place a
/// sidecar field is not posted as it stands.
#[derive(Serialize)]
struct SubtypeBody<'a> {
    subtype_field: &'a str,
    name: &'a str,
    code: i32,
    is_default: bool,
    default_values: &'a serde_json::Map<String, serde_json::Value>,
    domain_assignments: serde_json::Map<String, serde_json::Value>,
}

fn base64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// `POST /api/v1/datasets/{id}/branches`.
#[derive(Serialize)]
struct BranchBody<'a> {
    name: &'a str,
    created_by: &'a str,
}

/// `POST /api/v1/datasets/{id}/symbology`: the source's drawing info inside the
/// tag naming its format. `min_scale`, `max_scale` and `filter_expression` are
/// left out, which ptolemy reads as the rule applying at every scale to every
/// feature, and that is what a layer's own drawing info says.
#[derive(Serialize)]
struct SymbologyBody<'a> {
    name: &'a str,
    symbol: serde_json::Value,
    priority: i32,
}

/// `POST /api/v1/branches/{id}/commit`. The operations are the sidecar's
/// feature lines put in an array: each one already carries the `insert`,
/// `update` or `delete` tag ptolemy's `DiffOpRequest` is read by, so nothing
/// here rewrites them.
#[derive(Serialize)]
struct CommitBody<'a> {
    message: &'a str,
    author: &'a str,
    operations: &'a [FeatureOp],
    skip_calculation_rules: bool,
}

/// `POST /api/v1/branches/{branch}/features/{feature}/attachments`: the
/// sidecar's attachment with the file read and base64ed into `data`.
#[derive(Serialize)]
struct UploadBody<'a> {
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    content_type: Option<&'a str>,
    data: String,
    metadata: &'a serde_json::Value,
    created_by: &'a str,
}

/// `POST /api/v1/datasets/{id}/relationships`: the sidecar's class with each
/// side's dataset name swapped for the id it was created under.
#[derive(Serialize)]
struct RelationshipBody<'a> {
    name: &'a str,
    origin_dataset_id: &'a str,
    destination_dataset_id: &'a str,
    origin_primary_key: &'a str,
    origin_foreign_key: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    mapping: Option<RelationshipMappingBody<'a>>,
    cardinality: &'a str,
    forward_label: &'a str,
    backward_label: &'a str,
    is_composite: bool,
}

#[derive(Serialize)]
struct RelationshipMappingBody<'a> {
    dataset_id: &'a str,
    destination_primary_key: &'a str,
    destination_foreign_key: &'a str,
}
