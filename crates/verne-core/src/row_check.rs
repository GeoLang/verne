use std::collections::HashMap;
use std::io::BufRead;
use std::path::Path;
use std::pin::pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll, Waker};

use ptolemy_arcade::rule_result::{self, Constraint};
use ptolemy_arcade::value::{
    Feature, FeatureClass, FeatureSet, FeatureSetQuery, FeatureSetSource, Geometry,
    SpatialReference, field_value, keys_match,
};
use ptolemy_arcade::{Answer, GeometryQuery, Globals, Host, Program, Statistic, Value};
use ptolemy_core::geoconvert::wkb_shape;
use ptolemy_core::schema::{
    CodedValue, DatasetSchema, DatasetWriteRules, Domain, DomainConstraint, DomainFieldType,
    FieldDef, ResolvedVersion, Subtype, Subtypes, ValidationError, VersionOperation, parse_date,
};
use ptolemy_core::{Crs, GeometryRules, GeometryType, NativeGeometry};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::model::ItemKind;
use crate::sidecar::{
    AttributeRuleType, BreakingRow, DatasetPlan, ExtractionLog, NewAttributeRule, NewDomain,
    NewFeature, NewField,
};

#[derive(Debug, thiserror::Error)]
pub enum RowCheckError {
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
    #[error("ptolemy would refuse the dataset {dataset}: {message}")]
    Refused { dataset: String, message: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UncheckedRule {
    pub dataset: String,
    pub rule: String,
    pub reason: String,
}

#[derive(Debug, Default)]
pub struct RowCheck {
    pub breaking_rows: Vec<BreakingRow>,
    pub unchecked_rules: Vec<UncheckedRule>,
}

// the log stays readable when every row of a large class breaks one rule
const LOGGED_ROWS: usize = 20;

impl RowCheck {
    pub fn log(&self, log: &mut ExtractionLog) {
        for unchecked in &self.unchecked_rules {
            log.converted(
                &unchecked.dataset,
                ItemKind::AttributeSchema,
                format!("rows checked against attribute rule \"{}\"", unchecked.rule),
                format!("attribute rules of {}", unchecked.dataset),
                vec![format!(
                    "verne did not check the rows against this rule: {}. ptolemy checks them when the load creates the rule",
                    unchecked.reason
                )],
            );
        }
        let mut groups: Vec<(&str, &str, Vec<&BreakingRow>)> = Vec::new();
        for row in &self.breaking_rows {
            match groups
                .iter_mut()
                .find(|(dataset, rule, _)| *dataset == row.dataset && *rule == row.rule)
            {
                Some((_, _, rows)) => rows.push(row),
                None => groups.push((&row.dataset, &row.rule, vec![row])),
            }
        }
        for (dataset, rule, rows) in groups {
            let mut listed: Vec<String> = rows
                .iter()
                .take(LOGGED_ROWS)
                .map(|row| match row.object_id {
                    Some(object_id) => format!(
                        "object id {object_id}, feature {}: {}",
                        row.feature_id, row.message
                    ),
                    None => format!("feature {}: {}", row.feature_id, row.message),
                })
                .collect();
            if rows.len() > LOGGED_ROWS {
                listed.push(format!(
                    "{} more, all in breaking_rows of the sidecar",
                    rows.len() - LOGGED_ROWS
                ));
            }
            log.not_converted(
                dataset,
                ItemKind::AttributeSchema,
                format!(
                    "{} row{} breaking \"{rule}\"",
                    rows.len(),
                    if rows.len() == 1 { "" } else { "s" }
                ),
                format!(
                    "ptolemy refuses these rows, so `verne load` stops before its first request until they are fixed in ArcGIS and extracted again: {}",
                    listed.join("; ")
                ),
            );
        }
    }
}

// ─── The dataset as ptolemy holds it ────────────────────────────────

pub fn ptolemy_domain(new: &NewDomain) -> Result<Domain, String> {
    let field_type: DomainFieldType =
        serde_json::from_value(serde_json::Value::from(new.field_type.as_str()))
            .map_err(|error| error.to_string())?;
    let bound = |value: Option<f64>, name: &str| {
        value.ok_or_else(|| format!("ptolemy needs a {name} on a range domain and this has none"))
    };
    let date = |value: &Option<String>, name: &str| {
        let text = value.as_deref().ok_or_else(|| {
            format!("ptolemy needs a {name} on a date range domain and this has none")
        })?;
        parse_date(text).ok_or_else(|| format!("{name} {text} is not an RFC 3339 date"))
    };
    let constraint = match (&new.coded_values, field_type) {
        (Some(values), _) => DomainConstraint::Coded(
            serde_json::from_value::<Vec<CodedValue>>(values.clone())
                .map_err(|error| error.to_string())?,
        ),
        (None, DomainFieldType::Date) => DomainConstraint::DateRange {
            min: date(&new.range_min_date, "range_min_date")?,
            max: date(&new.range_max_date, "range_max_date")?,
        },
        (None, _) => DomainConstraint::Range {
            min: bound(new.range_min, "range_min")?,
            max: bound(new.range_max, "range_max")?,
        },
    };
    Domain::new(Uuid::now_v7(), new.name.clone(), field_type, constraint)
}

fn field_definition(field: &NewField) -> Result<FieldDef, serde_json::Error> {
    serde_json::from_value(serde_json::to_value(field)?)
}

struct StoredRow {
    feature_id: Uuid,
    object_id: Option<i64>,
    version: ResolvedVersion,
}

struct ExtractedDataset<'a> {
    plan: &'a DatasetPlan,
    path: Option<std::path::PathBuf>,
    class: Arc<FeatureClass>,
    crs: Crs,
    write_rules: DatasetWriteRules,
    catalog_id: Option<Uuid>,
    rows: OnceLock<Vec<StoredRow>>,
}

impl<'a> ExtractedDataset<'a> {
    fn new(plan: &'a DatasetPlan, directory: &Path) -> Result<Self, RowCheckError> {
        let refused = |message: String| RowCheckError::Refused {
            dataset: plan.dataset.name.clone(),
            message,
        };
        let dataset_id = Uuid::now_v7();
        let fields = plan
            .schema
            .fields
            .iter()
            .map(field_definition)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| refused(error.to_string()))?;
        let domains = plan
            .domains
            .iter()
            .map(|new| ptolemy_domain(new).map_err(|e| format!("domain {}: {e}", new.name)))
            .collect::<Result<Vec<_>, _>>()
            .map_err(refused)?;
        let schema = DatasetSchema {
            dataset_id,
            fields: fields.clone(),
            geometry_rules: GeometryRules {
                allowed_types: Vec::new(),
                bounds: None,
                max_vertices: None,
            },
        };
        schema.check_definition(&domains).map_err(refused)?;
        let subtypes = subtypes(plan, &domains).map_err(refused)?;
        let crs = match (plan.dataset.native_srid, &plan.dataset.native_crs_wkt) {
            (_, Some(wkt)) => Crs::Wkt(wkt.clone()),
            (Some(srid), None) => Crs::Epsg(srid),
            (None, None) => Crs::Epsg(plan.dataset.srid),
        };
        let geometry_type = GeometryType::parse(&plan.dataset.geometry_type).map_err(refused)?;
        Ok(ExtractedDataset {
            plan,
            path: plan.features.as_ref().map(|file| directory.join(file)),
            class: Arc::new(FeatureClass {
                dataset_id,
                fields,
                domains: domains.clone(),
                subtypes: subtypes.clone(),
                geometry_type,
                spatial_reference: match &crs {
                    Crs::Epsg(srid) => SpatialReference::Wkid(*srid),
                    Crs::Wkt(wkt) => SpatialReference::Wkt(wkt.clone()),
                },
            }),
            crs,
            // ptolemy stores no schema for a dataset the load sends none for
            write_rules: DatasetWriteRules {
                schema: (!plan.schema.is_empty()).then_some(schema),
                geometry_type,
                domains,
                subtypes,
            },
            catalog_id: plan
                .dataset
                .source_catalog_id
                .as_deref()
                .and_then(|id| Uuid::parse_str(id).ok()),
            rows: OnceLock::new(),
        })
    }

    fn for_each_row(
        &self,
        object_id: &dyn Fn(&str, usize, &NewFeature) -> Option<i64>,
        mut visit: impl FnMut(StoredRow) -> Result<(), RowCheckError>,
    ) -> Result<(), RowCheckError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let unreadable = |source| RowCheckError::Read {
            path: path.display().to_string(),
            source,
        };
        let file = std::fs::File::open(path).map_err(unreadable)?;
        for (index, line) in std::io::BufReader::new(file).lines().enumerate() {
            let line = line.map_err(unreadable)?;
            let bad = |message: String| RowCheckError::BadFeature {
                path: path.display().to_string(),
                line: index + 1,
                message,
            };
            let feature: NewFeature =
                serde_json::from_str(&line).map_err(|error| bad(error.to_string()))?;
            let object_id = object_id(&self.plan.dataset.name, index, &feature);
            let feature_id =
                Uuid::parse_str(&feature.feature_id).map_err(|error| bad(error.to_string()))?;
            let native = feature
                .native_geometry_wkb_hex
                .as_deref()
                .map(|text| bytes(text).ok_or_else(|| bad("the native geometry is not hex".into())))
                .transpose()?
                .and_then(|wkb| match feature.native_crs_wkt {
                    Some(wkt) => NativeGeometry::wkt(wkb, wkt),
                    None => NativeGeometry::epsg(wkb, feature.native_srid?),
                });
            let mut version = ResolvedVersion {
                feature_id,
                operation: VersionOperation::Insert,
                geometry_wkb: Some(
                    bytes(&feature.geometry_wkb_hex)
                        .ok_or_else(|| bad("the geometry is not hex".into()))?,
                ),
                properties: serde_json::Value::Object(feature.properties),
                native,
                valid_from: None,
                valid_to: None,
            };
            self.write_rules
                .apply_insert_defaults(&mut version.properties);
            visit(StoredRow {
                feature_id,
                object_id,
                version,
            })?;
        }
        Ok(())
    }

    fn rows(&self) -> Result<&[StoredRow], RowCheckError> {
        if let Some(rows) = self.rows.get() {
            return Ok(rows);
        }
        let mut rows = Vec::new();
        self.for_each_row(&|_, _, _| None, |row| {
            rows.push(row);
            Ok(())
        })?;
        // ptolemy answers a FeatureSet with no OrderBy in feature id order
        rows.sort_by_key(|row| row.feature_id);
        Ok(self.rows.get_or_init(|| rows))
    }

    fn source(&self, hidden_feature: Option<Uuid>) -> Arc<FeatureSetSource> {
        Arc::new(FeatureSetSource {
            class: self.class.clone(),
            branch_id: self.class.dataset_id,
            hidden_feature,
            related_keys: None,
        })
    }

    fn geometry(&self, version: &ResolvedVersion) -> Result<Option<Geometry>, String> {
        let Some(working) = &version.geometry_wkb else {
            return Ok(None);
        };
        let wkb = match &version.native {
            Some(native) if self.crs.names_native(native.srid(), native.crs_wkt()) => native.wkb(),
            _ if self.crs == Crs::Epsg(4326) => working,
            _ if wkb_shape(working).is_ok_and(|shape| shape.vertex_count == 0) => working,
            _ => {
                return Err(format!(
                    "feature {} has no original coordinates, and only ptolemy transforms the EPSG:4326 ones back",
                    version.feature_id
                ));
            }
        };
        Ok(Some(Geometry {
            wkb: wkb.to_vec(),
            spatial_reference: Some(self.class.spatial_reference.clone()),
            is_extent: false,
        }))
    }

    fn feature(
        &self,
        version: &ResolvedVersion,
        fields: Option<&[String]>,
        include_geometry: bool,
    ) -> Result<Feature, String> {
        let attributes = version
            .properties
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, _)| {
                fields.is_none_or(|fields| fields.iter().any(|field| keys_match(field, key)))
            })
            .map(|(key, json)| {
                let field = self.class.fields.iter().find(|f| keys_match(&f.name, key));
                (key.clone(), field_value(field, json))
            })
            .collect();
        Ok(Feature {
            id: Some(version.feature_id),
            attributes,
            geometry: match include_geometry {
                true => self.geometry(version)?,
                false => None,
            },
            class: Some(self.class.clone()),
        })
    }

    fn in_subtypes(&self, rule: &NewAttributeRule, properties: &serde_json::Value) -> bool {
        let Some(codes) = &rule.subtype_codes else {
            return true;
        };
        let Some(subtypes) = &self.class.subtypes else {
            return false;
        };
        properties
            .as_object()
            .and_then(|map| map.iter().find(|(key, _)| keys_match(key, &subtypes.field)))
            .and_then(|(_, value)| value.as_i64())
            .is_some_and(|code| codes.iter().any(|held| i64::from(*held) == code))
    }
}

fn subtypes(plan: &DatasetPlan, domains: &[Domain]) -> Result<Option<Subtypes>, String> {
    let Some(first) = plan.subtypes.first() else {
        return Ok(None);
    };
    let mut held = Vec::new();
    for subtype in &plan.subtypes {
        let mut domain_assignments = HashMap::new();
        for (field, name) in &subtype.domain_assignments {
            let domain = domains
                .iter()
                .find(|domain| domain.name == *name)
                .ok_or_else(|| {
                    format!(
                        "subtype {} assigns {field} the domain {name}, which the dataset does not have",
                        subtype.name
                    )
                })?;
            domain_assignments.insert(field.clone(), domain.id);
        }
        held.push(Subtype {
            code: subtype.code,
            name: subtype.name.clone(),
            default_values: subtype.default_values.clone(),
            domain_assignments,
        });
    }
    Ok(Some(Subtypes {
        field: first.subtype_field.clone(),
        default_code: plan
            .subtypes
            .iter()
            .find(|subtype| subtype.is_default)
            .map(|subtype| subtype.code),
        subtypes: held,
    }))
}

fn bytes(hex: &str) -> Option<Vec<u8>> {
    let digits = hex
        .chars()
        .map(|digit| digit.to_digit(16).map(|value| value as u8))
        .collect::<Option<Vec<u8>>>()?;
    let (pairs, []) = digits.as_chunks::<2>() else {
        return None;
    };
    Some(pairs.iter().map(|[high, low]| high << 4 | low).collect())
}

// ─── Evaluating constraint rules ────────────────────────────────────

enum Stop {
    NeedsPtolemy(String),
    Failed(RowCheckError),
}

struct ExtractedRows<'a> {
    datasets: &'a [ExtractedDataset<'a>],
    own: &'a ExtractedDataset<'a>,
    hidden_feature: Option<Uuid>,
    stop: Option<Stop>,
}

impl<'a> ExtractedRows<'a> {
    fn needs_ptolemy<T>(&mut self, reason: impl Into<String>) -> Result<T, String> {
        let reason = reason.into();
        self.stop = Some(Stop::NeedsPtolemy(reason.clone()));
        Err(reason)
    }

    fn selected(
        &mut self,
        query: &FeatureSetQuery,
    ) -> Result<(&'a ExtractedDataset<'a>, Vec<&'a StoredRow>), String> {
        if !query.limited.is_empty()
            || !query.filters.is_empty()
            || !query.spatial_filters.is_empty()
            || query.order.is_some()
        {
            return self
                .needs_ptolemy("it filters or orders a FeatureSet, which ptolemy does in PostGIS");
        }
        let dataset = self
            .datasets
            .iter()
            .find(|dataset| dataset.class.dataset_id == query.source.class.dataset_id)
            .ok_or("the FeatureSet reads a dataset outside the extraction")?;
        if dataset.path.is_none() {
            return self.needs_ptolemy(format!(
                "it reads {}, whose features were not extracted",
                dataset.plan.dataset.name
            ));
        }
        let rows = match dataset.rows() {
            Ok(rows) => rows,
            Err(error) => {
                let message = error.to_string();
                self.stop = Some(Stop::Failed(error));
                return Err(message);
            }
        };
        let limit = query.limit.map_or(usize::MAX, |limit| {
            usize::try_from(limit).unwrap_or(usize::MAX)
        });
        let selected = rows
            .iter()
            .filter(|row| Some(row.feature_id) != query.source.hidden_feature)
            .take(limit)
            .collect();
        Ok((dataset, selected))
    }
}

impl Host for ExtractedRows<'_> {
    async fn run_geometry_query(&mut self, _: GeometryQuery) -> Result<Answer, String> {
        self.needs_ptolemy("it computes with geometry, which ptolemy does in PostGIS")
    }

    async fn feature_set_by_name(&mut self, title: &str) -> Result<Arc<FeatureSetSource>, String> {
        let catalog_id = title
            .strip_prefix('{')
            .and_then(|inner| inner.strip_suffix('}'))
            .and_then(|inner| Uuid::parse_str(inner).ok());
        let found = self.datasets.iter().find(|dataset| match catalog_id {
            Some(id) => dataset.catalog_id == Some(id),
            None => dataset.plan.dataset.name == title,
        });
        let dataset =
            found.ok_or_else(|| format!("FeatureSetByName finds no dataset '{title}'"))?;
        let is_own = dataset.class.dataset_id == self.own.class.dataset_id;
        Ok(dataset.source(self.hidden_feature.filter(|_| is_own)))
    }

    async fn related_rows(
        &mut self,
        _: &Feature,
        _: &str,
    ) -> Result<Arc<FeatureSetSource>, String> {
        self.needs_ptolemy("it reads related rows")
    }

    async fn features(&mut self, query: &FeatureSetQuery) -> Result<Vec<Feature>, String> {
        let (dataset, rows) = self.selected(query)?;
        let features = rows
            .iter()
            .map(|row| {
                dataset.feature(
                    &row.version,
                    query.fields.as_deref(),
                    query.include_geometry,
                )
            })
            .collect::<Result<Vec<_>, _>>();
        match features {
            Ok(features) => Ok(features),
            Err(reason) => self.needs_ptolemy(reason),
        }
    }

    async fn count(&mut self, query: &FeatureSetQuery) -> Result<f64, String> {
        Ok(self.selected(query)?.1.len() as f64)
    }

    async fn statistic(
        &mut self,
        _: &FeatureSetQuery,
        _: Statistic,
        _: &str,
    ) -> Result<Option<f64>, String> {
        self.needs_ptolemy(
            "it reads a statistic of a FeatureSet, which ptolemy computes in PostGIS",
        )
    }

    async fn distinct(
        &mut self,
        _: &FeatureSetQuery,
        _: &[String],
    ) -> Result<Vec<Feature>, String> {
        self.needs_ptolemy(
            "it reads the distinct values of a FeatureSet, which ptolemy does in PostGIS",
        )
    }
}

struct ConstraintRule<'a> {
    rule: &'a NewAttributeRule,
    program: Program,
    // ptolemy checks stored features as an update unless the rule runs only on insert
    operation: VersionOperation,
    unchecked: Option<String>,
    breaking: Vec<BreakingRow>,
}

fn constraint_rules(plan: &DatasetPlan) -> Result<Vec<ConstraintRule<'_>>, RowCheckError> {
    let mut rules = Vec::new();
    for rule in &plan.attribute_rules {
        if !rule.enabled || rule.rule_type != AttributeRuleType::Constraint {
            continue;
        }
        let runs_on = |event: &str| rule.trigger_event.split(',').any(|held| held == event);
        let operation = match (runs_on("update"), runs_on("insert")) {
            (true, _) => VersionOperation::Update,
            (false, true) => VersionOperation::Insert,
            (false, false) => continue,
        };
        rules.push(ConstraintRule {
            rule,
            program: ptolemy_arcade::parse(&rule.expression).map_err(|error| {
                RowCheckError::Refused {
                    dataset: plan.dataset.name.clone(),
                    message: format!("attribute rule {}: {error}", rule.name),
                }
            })?,
            operation,
            unchecked: None,
            breaking: Vec::new(),
        });
    }
    Ok(rules)
}

enum Outcome {
    Passed,
    Broken(String),
    Unchecked(String),
}

fn evaluate(
    held: &ConstraintRule<'_>,
    own: &ExtractedDataset<'_>,
    datasets: &[ExtractedDataset<'_>],
    row: &StoredRow,
    now: OffsetDateTime,
) -> Result<Outcome, RowCheckError> {
    let feature = match own.feature(&row.version, None, true) {
        Ok(feature) => Value::Feature(Arc::new(feature)),
        Err(reason) => return Ok(Outcome::Unchecked(reason)),
    };
    let is_insert = held.operation == VersionOperation::Insert;
    let original = match is_insert {
        true => Value::Null,
        false => feature.clone(),
    };
    let hidden_feature = is_insert.then_some(row.feature_id);
    let globals = Globals::new(now)
        .with("$feature", feature)
        .with("$originalfeature", original)
        .with(
            "$editcontext",
            Value::dictionary(vec![
                (
                    "editType".into(),
                    Value::text(match is_insert {
                        true => "INSERT",
                        false => "UPDATE",
                    }),
                ),
                ("editTag".into(), Value::text("")),
            ]),
        )
        .with(
            "$featureset",
            Value::FeatureSet(Arc::new(FeatureSet::Query(FeatureSetQuery::every_feature(
                own.source(hidden_feature),
            )))),
        )
        .with("$datastore", Value::Datastore);
    let mut host = ExtractedRows {
        datasets,
        own,
        hidden_feature,
        stop: None,
    };
    let evaluated = {
        let mut evaluation = pin!(ptolemy_arcade::evaluate(&held.program, &globals, &mut host));
        match evaluation
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(evaluated) => evaluated,
            Poll::Pending => unreachable!("every answer of ExtractedRows is ready at once"),
        }
    };
    match host.stop {
        Some(Stop::Failed(error)) => return Err(error),
        Some(Stop::NeedsPtolemy(reason)) => return Ok(Outcome::Unchecked(reason)),
        None => {}
    }
    let constraint = evaluated
        .map_err(|error| format!("the expression failed: {error}"))
        .and_then(|value| rule_result::constraint(value).map_err(|error| error.to_string()));
    Ok(match constraint {
        Ok(Constraint::Passed) => Outcome::Passed,
        Ok(Constraint::Refused(Some(message))) | Err(message) => Outcome::Broken(message),
        Ok(Constraint::Refused(None)) => Outcome::Broken(
            held.rule
                .error_message
                .clone()
                .expect("a carried constraint rule has an error message"),
        ),
    })
}

fn schema_rule(violation: &ValidationError) -> String {
    match &violation.field {
        Some(field) => format!("{} of {field}", violation.rule),
        None => violation.rule.clone(),
    }
}

pub fn check_rows(
    directory: &Path,
    plans: &[DatasetPlan],
    object_id: &dyn Fn(&str, usize, &NewFeature) -> Option<i64>,
) -> Result<RowCheck, RowCheckError> {
    let datasets = plans
        .iter()
        .map(|plan| ExtractedDataset::new(plan, directory))
        .collect::<Result<Vec<_>, _>>()?;
    let now = OffsetDateTime::now_utc();
    let mut check = RowCheck::default();
    for dataset in &datasets {
        let name = &dataset.plan.dataset.name;
        let mut rules = constraint_rules(dataset.plan)?;
        dataset.for_each_row(object_id, |row| {
            let breaking = |rule: String, message: String| BreakingRow {
                dataset: name.clone(),
                rule,
                object_id: row.object_id,
                feature_id: row.feature_id.to_string(),
                message,
            };
            check.breaking_rows.extend(
                dataset
                    .write_rules
                    .check(&row.version)
                    .into_iter()
                    .map(|violation| breaking(schema_rule(&violation), violation.message)),
            );
            for held in rules.iter_mut().filter(|held| held.unchecked.is_none()) {
                if !dataset.in_subtypes(held.rule, &row.version.properties) {
                    continue;
                }
                match evaluate(held, dataset, &datasets, &row, now)? {
                    Outcome::Passed => {}
                    Outcome::Broken(message) => held
                        .breaking
                        .push(breaking(held.rule.name.clone(), message)),
                    Outcome::Unchecked(reason) => held.unchecked = Some(reason),
                }
            }
            Ok(())
        })?;
        for held in rules {
            match held.unchecked {
                Some(reason) => check.unchecked_rules.push(UncheckedRule {
                    dataset: name.clone(),
                    rule: held.rule.name.clone(),
                    reason,
                }),
                None => check.breaking_rows.extend(held.breaking),
            }
        }
    }
    Ok(check)
}
