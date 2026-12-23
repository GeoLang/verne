//! What an extraction produces: the datasets, domains, subtypes, relationship
//! classes, features, attachments and symbology to create in ptolemy, and a log
//! of what was taken and what was left behind. The features and the attachment
//! bytes are files beside this one and are named from here rather than held in
//! it.
//!
//! Every request-shaped struct here mirrors a ptolemy request body field for
//! field, so loading is a POST of the struct rather than a translation that can
//! drift from the API. Four fields cannot mirror one. A subtype's domain
//! assignments, a relationship's two sides and a topology rule's datasets name
//! ptolemy rows by the id of a
//! thing that does not exist until the load is running, so those carry the
//! source's names and the loader does the swap; both are typed as maps and
//! names rather than as ids, so the swap cannot be forgotten. The third is an
//! attachment's bytes, which ptolemy takes as base64 in the body: keeping a
//! blob in here would make the sidecar unreadable, so the bytes are a file
//! beside it and the loader encodes them. The fourth is a dataset's drawing
//! info, which is the source's own document and not a ptolemy shape at all: the
//! loader wraps it in the tag that says which format it is in and posts that as
//! ptolemy's free-form symbol.
//!
//! Pure serde: no GDAL, no HTTP, no filesystem.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::model::{Item, ItemKind, SourceDescription, Verdict};

/// The sidecar's name inside an extraction directory. Both names are here
/// rather than with the adapter that writes them: they are the layout of an
/// extraction, and the loader has to find one without knowing what read it.
pub const SIDECAR_FILE: &str = "sidecar.json";

/// The GeoPackage's name inside an extraction directory.
pub const GEOPACKAGE_FILE: &str = "features.gpkg";

/// Where the per-dataset feature files go, one line of JSON per feature.
///
/// The features are in the GeoPackage as well, and this is a second copy of
/// them. The loader reads no GeoPackage; reading one with a SQLite crate would
/// mean decoding the GeoPackage geometry header and re-deriving each column's
/// JSON type from SQLite's dynamic one, which the extraction has already done. The cost of the copy is disk: an extraction directory holds
/// every feature twice.
pub const FEATURES_DIR: &str = "features";

/// Where the attachment blobs go, one file each.
pub const ATTACHMENTS_DIR: &str = "attachments";

/// The most one feature's JSON may be, in bytes.
///
/// ptolemy reads a commit body with axum's JSON extractor and raises no limit
/// of its own, so the 2 MB default stands: a body over it comes back 413 with
/// the body never read. This is that with room for the rest of the batch, and
/// it is one number rather than two because it answers both questions. An
/// extraction will not write a feature bigger than this, since nothing could
/// ever commit it, and a load flushes a batch before it would cross it.
///
/// One real feature hits this: the outermost hydrologic unit boundary of a
/// USGS geodatabase is a single polygon of 2.7 MB.
pub const MAX_FEATURE_BYTES: usize = 1024 * 1024;

/// A dataset to create: `POST /api/v1/datasets`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewDataset {
    pub name: String,
    pub srid: i32,
    /// One of ptolemy's names: `point`, `linestring`, `polygon`, `multipoint`,
    /// `multilinestring`, `multipolygon`, `geometrycollection`, `geometry`.
    /// Anything else is read there as `point` without complaint, so an
    /// extraction maps every type itself instead of letting that default decide.
    pub geometry_type: String,
    /// The operator who ran the extraction. With auth on ptolemy overwrites it
    /// with the token subject; it is here so the sidecar says who made it even
    /// when it is never loaded.
    pub created_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_srid: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_crs_wkt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_catalog_id: Option<String>,
}

/// One column: ptolemy's `FieldDef`.
///
/// `allowed_values`, `min` and `max` are left out. They all default on the
/// wire, and verne fills none of them: what would go in them is a domain, and
/// domains are carried as domains.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewField {
    pub name: String,
    /// One of ptolemy's names: `string`, `integer`, `float`, `boolean`,
    /// `array`, `object`, `date`. Unlike a dataset's geometry type, an unknown name is
    /// rejected there rather than defaulted, so a wrong one fails the load
    /// rather than landing quietly.
    pub field_type: String,
    /// Whether a feature must carry a value. Read off the source column's
    /// nullability, so ptolemy demands exactly what the geodatabase did.
    pub required: bool,
    /// The label the source's users read the column by, where it had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
}

/// A dataset's schema: `PUT /api/v1/datasets/{id}/schema`.
///
/// `geometry_rules` is left out: it defaults there, and the dataset already
/// says what geometry it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSchema {
    pub fields: Vec<NewField>,
}

impl NewSchema {
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }
}

/// A coded or range domain: `POST /api/v1/datasets/{id}/domains`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewDomain {
    pub name: String,
    /// `coded_value` or `range`.
    pub domain_type: String,
    /// `string`, `integer`, `float` or `date`.
    pub field_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coded_values: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range_min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range_max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range_min_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range_max_date: Option<String>,
}

impl NewDomain {
    /// Codes and their labels, in the `[{"code": ..., "name": ...}]` shape
    /// ptolemy's schema documents for the column.
    pub fn coded<C: Into<serde_json::Value>, L: Into<String>>(
        name: impl Into<String>,
        field_type: impl Into<String>,
        values: impl IntoIterator<Item = (C, L)>,
    ) -> Self {
        let coded: Vec<serde_json::Value> = values
            .into_iter()
            .map(|(code, label)| {
                let code: serde_json::Value = code.into();
                serde_json::json!({ "code": code, "name": label.into() })
            })
            .collect();
        NewDomain {
            name: name.into(),
            domain_type: "coded_value".into(),
            field_type: field_type.into(),
            coded_values: Some(serde_json::Value::Array(coded)),
            range_min: None,
            range_max: None,
            range_min_date: None,
            range_max_date: None,
        }
    }

    pub fn range(
        name: impl Into<String>,
        field_type: impl Into<String>,
        min: Option<f64>,
        max: Option<f64>,
    ) -> Self {
        NewDomain {
            name: name.into(),
            domain_type: "range".into(),
            field_type: field_type.into(),
            coded_values: None,
            range_min: min,
            range_max: max,
            range_min_date: None,
            range_max_date: None,
        }
    }

    pub fn date_range(name: impl Into<String>, min: Option<String>, max: Option<String>) -> Self {
        NewDomain {
            name: name.into(),
            domain_type: "range".into(),
            field_type: "date".into(),
            coded_values: None,
            range_min: None,
            range_max: None,
            range_min_date: min,
            range_max_date: max,
        }
    }
}

/// A subtype: `POST /api/v1/datasets/{id}/subtypes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSubtype {
    pub subtype_field: String,
    pub name: String,
    pub code: i32,
    pub is_default: bool,
    /// Field to default value, ptolemy's `default_values` unchanged.
    pub default_values: serde_json::Map<String, serde_json::Value>,
    /// Field to domain *name*. ptolemy's `domain_assignments` holds the id of a
    /// domain row, and no domain has one until it is loaded, so the loader
    /// swaps each name for the id that domain came back with.
    pub domain_assignments: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttributeRuleType {
    Calculation,
    Constraint,
    Validation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewAttributeRule {
    pub name: String,
    pub rule_type: AttributeRuleType,
    pub trigger_event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_name: Option<String>,
    pub expression: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub enabled: bool,
    pub execution_order: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtype_codes: Option<Vec<i32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triggering_fields: Option<Vec<String>>,
    pub is_editable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_number: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub batch: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TopologyRuleKind {
    PolygonsMustNotOverlap,
    PolygonsMustNotHaveGaps,
    MustBeCoveredByFeature,
    MustBeCoveredByDataset,
    LinesMustNotSelfIntersect,
    LinesMustNotHaveDangles,
    LineEndpointsMustBeCoveredBy,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewTopologyRule {
    pub topology: String,
    pub rule: TopologyRuleKind,
    pub dataset: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtype_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covering_dataset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covering_subtype_code: Option<i32>,
    pub tolerance: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tolerance_srid: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tolerance_crs_wkt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BreakingRow {
    pub dataset: String,
    pub rule: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_id: Option<i64>,
    pub feature_id: String,
    pub message: String,
}

/// A relationship class: `POST /api/v1/datasets/{id}/relationships`.
///
/// Both sides are dataset *names* for the same reason a subtype names its
/// domains: the ids do not exist until the datasets are created. The path
/// parameter is ignored by ptolemy, which reads the two sides out of the body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewRelationship {
    pub name: String,
    pub origin_dataset: String,
    pub destination_dataset: String,
    pub origin_primary_key: String,
    /// The field holding the origin's key, on the destination or on the mapping dataset.
    pub origin_foreign_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mapping: Option<NewRelationshipMapping>,
    /// `one_to_one`, `one_to_many` or `many_to_many`.
    pub cardinality: String,
    pub forward_label: String,
    pub backward_label: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_composite: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewRelationshipMapping {
    pub dataset: String,
    pub destination_primary_key: String,
    pub destination_foreign_key: String,
}

impl NewRelationship {
    pub fn relates(&self, dataset: &str) -> bool {
        self.origin_dataset == dataset || self.destination_dataset == dataset
    }

    pub fn is_keyed_on(&self, dataset: &str, field: &str) -> bool {
        let foreign_key_dataset = match &self.mapping {
            Some(mapping) => &mapping.dataset,
            None => &self.destination_dataset,
        };
        let mapped = self.mapping.iter().flat_map(|mapping| {
            [
                (&self.destination_dataset, &mapping.destination_primary_key),
                (&mapping.dataset, &mapping.destination_foreign_key),
            ]
        });
        [
            (&self.origin_dataset, &self.origin_primary_key),
            (foreign_key_dataset, &self.origin_foreign_key),
        ]
        .into_iter()
        .chain(mapped)
        .any(|(keyed_dataset, key)| keyed_dataset == dataset && key == field)
    }
}

pub const COMPOSITE_LOSS: &str = "the class is composite, and ptolemy stores the flag but does not delete the related rows of a deleted origin row";

pub fn generated_key_loss(dataset: &str, field: &str) -> String {
    format!(
        "the class is keyed on {dataset}.{field}, which ArcGIS fills in on every new row and ptolemy does not, so a feature created in ptolemy has no related features through this class until it is given a value"
    )
}

/// One feature to insert: one `insert` operation of ptolemy's
/// `POST /api/v1/branches/{id}/commit`, tag included, so a commit body is
/// these lines put in an array and nothing else.
///
/// The id is minted by the extraction rather than left to ptolemy, which is
/// what lets an attachment name the feature it belongs to without the load
/// reading anything back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename = "insert")]
pub struct NewFeature {
    pub feature_id: String,
    /// The geometry as hex WKB. A row from a table with no geometry, or a row
    /// whose geometry is null, carries an empty geometry collection: ptolemy's
    /// insert has no way to say "no geometry" that is not also how it says
    /// "deleted".
    pub geometry_wkb_hex: String,
    pub properties: serde_json::Map<String, serde_json::Value>,
    /// The geometry as the source recorded it, before the transform to 4326.
    /// Only on features that were transformed: ptolemy stores an absent one as
    /// NULL, its word for "no distinct original". Its reference comes as
    /// exactly one of the EPSG code or, when no single code names it (a
    /// compound reference), the full WKT definition. ptolemy refuses the
    /// geometry alone, both namings, or a naming with no geometry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_geometry_wkb_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_srid: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_crs_wkt: Option<String>,
}

/// One feature to change: one `update` operation of the same commit route,
/// mirroring ptolemy's `DiffOpRequest::Update` field for field. Everything but
/// the id is optional there, but a delta extraction fills geometry, properties
/// and the original together: it cannot know which of them changed, and
/// ptolemy reads an omitted original as "the new version has no original",
/// never as inherited, so leaving it off would strip it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename = "update")]
pub struct UpdateFeature {
    /// The id the previous extraction minted, which is what makes this an
    /// update of that feature rather than a second copy of it.
    pub feature_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry_wkb_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub properties: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_geometry_wkb_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_srid: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_crs_wkt: Option<String>,
}

/// One feature to delete: one `delete` operation of the commit route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename = "delete")]
pub struct DeleteFeature {
    pub feature_id: String,
}

/// One line of a feature file. Untagged on the way out because each struct
/// already carries the `type` tag ptolemy's commit reads, so a line
/// serialises exactly as the operation it is and a full extraction's
/// insert-only files parse unchanged.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum FeatureOp {
    Insert(NewFeature),
    Update(UpdateFeature),
    Delete(DeleteFeature),
}

/// By hand because the untagged derive takes the first variant whose fields
/// fit, and a delete line fits an update whose fields are all optional: the
/// tag has to decide, as it does in ptolemy.
impl<'de> Deserialize<'de> for FeatureOp {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error;
        let value = serde_json::Value::deserialize(deserializer)?;
        let tag = value
            .get("type")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| D::Error::missing_field("type"))?;
        match tag.as_str() {
            "insert" => serde_json::from_value(value).map(FeatureOp::Insert),
            "update" => serde_json::from_value(value).map(FeatureOp::Update),
            "delete" => serde_json::from_value(value).map(FeatureOp::Delete),
            other => {
                return Err(D::Error::unknown_variant(
                    other,
                    &["insert", "update", "delete"],
                ));
            }
        }
        .map_err(D::Error::custom)
    }
}

/// One attachment: `POST /api/v1/branches/{branch}/features/{feature}/attachments`
/// with the bytes in a file instead of inline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewAttachment {
    /// The dataset the feature belongs to, by the name the sidecar creates it
    /// under. The upload route wants a branch, and the branch is the one the
    /// load made for this dataset.
    pub dataset: String,
    /// The feature it hangs off, as minted in that dataset's feature file.
    pub feature_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// The file holding the bytes, named relative to the sidecar. The one
    /// field that is not what ptolemy is sent: the loader reads the file and
    /// base64s it into `data`.
    pub file: String,
    /// Every column of the source row that is not the blob itself, so nothing
    /// the `__ATTACH` table held is dropped without being written down.
    pub metadata: serde_json::Value,
    pub created_by: String,
    /// The id the source knows this attachment by, where it has one of its
    /// own: an ArcGIS service's `globalId`. Not sent to ptolemy, which mints
    /// its own id. It is here so a later delta can pair a change to this
    /// attachment with the copy already loaded, and absent means unpairable,
    /// which is what a sidecar written before this field held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_id: Option<String>,
}

/// One attachment to remove. ptolemy keys an attachment by an id of its own
/// and an extraction never sees one, so what pairs the two is the file name on
/// the feature: the loader lists that feature's attachments and matches it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteAttachment {
    pub dataset: String,
    pub feature_id: String,
    pub name: String,
    /// The source's own id for what was deleted, so the sidecar says which
    /// attachment this was about and a later delta can pair against it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_id: Option<String>,
}

/// What to do about one attachment. A full extraction writes adds and nothing
/// else, and a delta writes what the change file said happened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AttachmentOp {
    Add(NewAttachment),
    /// New bytes for an attachment already loaded. ptolemy has no update
    /// route for one, so the loader uploads these bytes and deletes the copy
    /// this names, which is why the payload is an add's.
    Update(NewAttachment),
    Delete(DeleteAttachment),
}

/// By hand for the reason [`FeatureOp`]'s is, plus one of its own: a sidecar
/// written before an attachment could change carries no tag, and every
/// attachment in one is an add.
impl<'de> Deserialize<'de> for AttachmentOp {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error;
        let value = serde_json::Value::deserialize(deserializer)?;
        match value.get("op").and_then(serde_json::Value::as_str) {
            None | Some("add") => serde_json::from_value(value).map(AttachmentOp::Add),
            Some("update") => serde_json::from_value(value).map(AttachmentOp::Update),
            Some("delete") => serde_json::from_value(value).map(AttachmentOp::Delete),
            Some(other) => {
                return Err(D::Error::unknown_variant(
                    other,
                    &["add", "update", "delete"],
                ));
            }
        }
        .map_err(D::Error::custom)
    }
}

impl AttachmentOp {
    /// The dataset whose branch the operation goes to.
    pub fn dataset(&self) -> &str {
        match self {
            AttachmentOp::Add(held) | AttachmentOp::Update(held) => &held.dataset,
            AttachmentOp::Delete(held) => &held.dataset,
        }
    }

    /// The feature it hangs off.
    pub fn feature_id(&self) -> &str {
        match self {
            AttachmentOp::Add(held) | AttachmentOp::Update(held) => &held.feature_id,
            AttachmentOp::Delete(held) => &held.feature_id,
        }
    }

    /// The file name, which is what the loader matches an existing attachment
    /// on and what an upload is named.
    pub fn name(&self) -> &str {
        match self {
            AttachmentOp::Add(held) | AttachmentOp::Update(held) => &held.name,
            AttachmentOp::Delete(held) => &held.name,
        }
    }

    pub fn global_id(&self) -> Option<&str> {
        match self {
            AttachmentOp::Add(held) | AttachmentOp::Update(held) => held.global_id.as_deref(),
            AttachmentOp::Delete(held) => held.global_id.as_deref(),
        }
    }
}

/// One dataset and everything ptolemy hangs off it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DatasetPlan {
    /// What the source called it.
    pub source_table: String,
    /// The GeoPackage layer holding its features, absent when none was written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    /// The file of [`NewFeature`] lines to commit, named relative to the
    /// sidecar. Absent when the extraction wrote none. Defaulted on the wire
    /// because a sidecar written before features were loaded at all had none
    /// to name, so reading it as "no features" is the truth about it and not a
    /// silent drop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub features: Option<String>,
    /// The source's object id column, when it names one. What a later
    /// `--since` pairs its diff on: without it a delta cannot tell an edit
    /// from a new feature. Absent on sidecars written before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_id_field: Option<String>,
    /// How the source drew this table, in the source's own words and untouched:
    /// an ArcGIS layer's whole `drawingInfo`. The loader wraps it in a format
    /// tag and posts it as one symbology rule, which is the fourth field here
    /// that is not sent as it stands.
    ///
    /// Absent means the source said nothing about drawing, which is every
    /// geodatabase and KML extraction and every sidecar written before this
    /// field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drawing_info: Option<serde_json::Value>,
    pub dataset: NewDataset,
    /// No serde default: a sidecar written before schemas existed would
    /// otherwise load with an empty one and drop every alias without saying so,
    /// which is the failure this field was added to stop.
    pub schema: NewSchema,
    pub domains: Vec<NewDomain>,
    pub subtypes: Vec<NewSubtype>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attribute_rules: Vec<NewAttributeRule>,
}

/// Everything an extraction produced, with the bulk of it named rather than
/// held: a dataset's features are a file beside this one, and so are an
/// attachment's bytes.
///
/// The order of the fields is the order a load has to run in: a dataset before
/// the domains and subtypes that reference it, every dataset before a
/// relationship class, which names two of them, and the attachments last of
/// all, because each one hangs off a feature on a branch and neither exists
/// until its dataset has been created and committed to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sidecar {
    /// The source it came out of, as the report describes it.
    pub source: SourceDescription,
    /// True on a delta extraction: the feature files hold update and delete
    /// operations beside inserts, and the loader commits onto the datasets an
    /// earlier load created instead of creating anything.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incremental: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ptolemy_dataset_ids: BTreeMap<String, String>,
    /// The GeoPackage the features went to, named relative to the sidecar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geopackage: Option<String>,
    pub datasets: Vec<DatasetPlan>,
    pub relationships: Vec<NewRelationship>,
    /// Every attachment that could be attributed to a feature, as the
    /// operation to apply to it: a full extraction's are all adds, and a
    /// delta's are what the source said changed. One that could not be
    /// attributed is not in here: it is a skipped entry in the log with the
    /// reason. Defaulted on the wire for the same reason
    /// `DatasetPlan::features` is.
    #[serde(default)]
    pub attachments: Vec<AttachmentOp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topology_rules: Vec<NewTopologyRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub breaking_rows: Vec<BreakingRow>,
    pub log: ExtractionLog,
}

impl Sidecar {
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("a sidecar holds only serialisable values")
    }

    pub fn from_json(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }

    /// The plan for a dataset by the name it will have in ptolemy.
    pub fn dataset(&self, name: &str) -> Option<&DatasetPlan> {
        self.datasets.iter().find(|plan| plan.dataset.name == name)
    }
}

/// A file name that stands for a table or an attachment without carrying
/// anything a path could act on. Anything outside the safe set becomes an
/// underscore, so two names can collide, which is why every attachment file
/// is also prefixed with its row number.
pub fn safe_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('.').to_string();
    if cleaned.is_empty() {
        "unnamed".to_string()
    } else {
        cleaned
    }
}

pub fn dataset_file_name(dataset: &str) -> String {
    let cleaned = safe_file_name(dataset);
    if cleaned == dataset {
        return cleaned;
    }
    format!("{cleaned}-{:016x}", fnv1a(&[dataset.as_bytes()]))
}

pub fn fnv1a(parts: &[&[u8]]) -> u64 {
    // the standard library's hasher may give another value in another rust release
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in parts.iter().copied().flatten() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// What an extraction did with one thing.
///
/// For a thing the inventory judged, which variant it gets is decided by the
/// verdict and not by the caller, so the log cannot claim something came across
/// whole that the report called approximated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    /// Written out with nothing left behind.
    Carried,
    /// Written out, minus these.
    CarriedWithLoss { losses: Vec<String> },
    /// Not written out, and why.
    Skipped { reason: String },
}

impl Action {
    /// Carried when there is nothing to lose, and approximated otherwise, so a
    /// loss cannot be added without downgrading the entry that reports it.
    fn of(losses: Vec<String>) -> Self {
        if losses.is_empty() {
            Action::Carried
        } else {
            Action::CarriedWithLoss { losses }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    /// Where it was in the source, in the source's own terms.
    pub location: String,
    pub kind: ItemKind,
    pub detail: String,
    #[serde(flatten)]
    pub action: Action,
    /// Where it landed: a GeoPackage layer, or a section of the sidecar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
}

/// Who ran an extraction, when, and what came of everything it met.
///
/// The licence terms this exists for want an extraction to be accountable
/// rather than promised, so the operator is recorded and nothing verne read
/// goes unmentioned: an item the extraction passed over is an entry saying so,
/// never an absence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractionLog {
    /// The operator who ran it, as they named themselves.
    pub operator: String,
    /// RFC 3339, UTC.
    pub extracted_at: String,
    pub entries: Vec<LogEntry>,
}

impl ExtractionLog {
    pub fn new(operator: impl Into<String>) -> Self {
        ExtractionLog {
            operator: operator.into(),
            extracted_at: OffsetDateTime::now_utc()
                .format(&Rfc3339)
                .expect("the current time formats as RFC 3339"),
            entries: Vec::new(),
        }
    }

    /// A row of the report, written out at `destination`.
    ///
    /// The verdict decides how the entry reads: an approximated item is logged
    /// with the report's own words for what it lost, and an item with no home
    /// at all is logged as skipped however sure the caller was that it wrote
    /// something.
    pub fn carried(&mut self, item: &Item, destination: impl Into<String>) {
        let (action, destination) = match &item.verdict {
            Verdict::Faithful { .. } => (Action::Carried, Some(destination.into())),
            Verdict::Approximated { losses, .. } => (
                Action::CarriedWithLoss {
                    losses: losses.iter().map(str::to_string).collect(),
                },
                Some(destination.into()),
            ),
            Verdict::Unsupported { reason } | Verdict::NotApplicable { reason } => (
                Action::Skipped {
                    reason: reason.clone(),
                },
                None,
            ),
        };
        self.push(item, action, destination);
    }

    /// A row of the report the extraction did not write out. A report that
    /// already said why there is no home for it wins over the caller's reason,
    /// so the two cannot give different accounts of the same row.
    pub fn skipped(&mut self, item: &Item, reason: impl Into<String>) {
        let reason = match &item.verdict {
            Verdict::Unsupported { reason } | Verdict::NotApplicable { reason } => reason.clone(),
            Verdict::Faithful { .. } | Verdict::Approximated { .. } => reason.into(),
        };
        self.push(item, Action::Skipped { reason }, None);
    }

    /// Something the extraction itself did that no verdict covers. The
    /// inventory judges the source against the platform and says nothing about
    /// the file verne writes on the way, so what the GeoPackage step drops is
    /// recorded here.
    pub fn converted(
        &mut self,
        location: impl Into<String>,
        kind: ItemKind,
        detail: impl Into<String>,
        destination: impl Into<String>,
        losses: Vec<String>,
    ) {
        self.entries.push(LogEntry {
            location: location.into(),
            kind,
            detail: detail.into(),
            action: Action::of(losses),
            destination: Some(destination.into()),
        });
    }

    /// Something the extraction did not do, for a reason no verdict covers.
    /// The counterpart of [`Self::converted`]: a whole class whose features
    /// could not be sent is not an absence, it is an entry saying so.
    pub fn not_converted(
        &mut self,
        location: impl Into<String>,
        kind: ItemKind,
        detail: impl Into<String>,
        reason: impl Into<String>,
    ) {
        self.entries.push(LogEntry {
            location: location.into(),
            kind,
            detail: detail.into(),
            action: Action::Skipped {
                reason: reason.into(),
            },
            destination: None,
        });
    }

    fn push(&mut self, item: &Item, action: Action, destination: Option<String>) {
        self.entries.push(LogEntry {
            location: item.location.clone(),
            kind: item.kind,
            detail: item.detail.clone(),
            action,
            destination,
        });
    }

    pub fn counts(&self) -> LogCounts {
        let mut counts = LogCounts {
            total: self.entries.len(),
            carried: 0,
            approximated: 0,
            skipped: 0,
        };
        for entry in &self.entries {
            match entry.action {
                Action::Carried => counts.carried += 1,
                Action::CarriedWithLoss { .. } => counts.approximated += 1,
                Action::Skipped { .. } => counts.skipped += 1,
            }
        }
        counts
    }

    pub fn to_markdown(&self) -> String {
        let counts = self.counts();
        let mut lines = vec![
            "# Verne extraction log".to_string(),
            String::new(),
            format!("Extracted by {} at {}.", self.operator, self.extracted_at),
            String::new(),
            format!("**{}**", counts.sentence()),
            String::new(),
            "| Location | Kind | Detail | Action | Went to | What was lost or why not |"
                .to_string(),
            "|---|---|---|---|---|---|".to_string(),
        ];
        for entry in &self.entries {
            let (action, note) = match &entry.action {
                Action::Carried => ("carried", String::new()),
                Action::CarriedWithLoss { losses } => ("approximated", losses.join("; ")),
                Action::Skipped { reason } => ("skipped", reason.clone()),
            };
            lines.push(format!(
                "| {} | {} | {} | {} | {} | {} |",
                cell(&entry.location),
                entry.kind,
                cell(&entry.detail),
                action,
                cell(entry.destination.as_deref().unwrap_or("nothing")),
                cell(&note),
            ));
        }
        lines.push(String::new());
        lines.join("\n")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogCounts {
    pub total: usize,
    pub carried: usize,
    pub approximated: usize,
    pub skipped: usize,
}

impl LogCounts {
    pub fn sentence(&self) -> String {
        format!(
            "{} things: {} carried whole, {} approximated, {} skipped.",
            self.total, self.carried, self.approximated, self.skipped
        )
    }
}

fn cell(text: &str) -> String {
    text.replace('|', r"\|").replace('\n', " ")
}
