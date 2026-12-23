//! One pass over the geodatabase, tallying what it holds. No verdicts here.

use std::collections::BTreeMap;

use geoplumb::elements::filegdb::{FieldValue, GeometryDefinition};
use geoplumb::elements::{FieldDomain, Geodatabase, Relationship};

use crate::definition::{self, Definition};
use crate::source::GdbError;
use crate::topology::{self, Topology};

/// Definition roots verne inventories in a row of their own, so anything else
/// in the catalogue is an item it cannot interpret.
const INTERPRETED_ROOTS: &[&str] = &[
    "DEWorkspace",
    "DEFeatureDataset",
    "DEFeatureClassInfo",
    "DETableInfo",
    "DERelationshipClassInfo",
    "DETopology",
];

/// What a table is for, which decides whether verne reads it as data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableRole {
    /// A feature class or table the operator put there.
    User,
    /// A GDB_* table: the geodatabase's own bookkeeping.
    System,
    /// A `*__ATTACH` table: the blobs behind an attachment relationship.
    Attachment,
    TopologyErrors,
}

#[derive(Debug)]
pub struct Field {
    pub name: String,
    /// The Esri alias, absent when the field never had one.
    pub alias: Option<String>,
    pub kind: String,
    pub domain: Option<String>,
    /// Whether the column refuses a null. ptolemy's schema calls the same thing
    /// `required`, the other way round.
    pub not_null: bool,
}

#[derive(Debug)]
pub struct Table {
    pub name: String,
    pub role: TableRole,
    /// Absent for a table without geometry.
    pub geometry: Option<GeometryDefinition>,
    /// EPSG code of the layer's spatial reference. Absent when the layer has
    /// none, or has one no authority names.
    pub srid: Option<i32>,
    /// The name of that spatial reference. A layer can have a reference that
    /// can be transformed out of and no EPSG code for it, so this is what says
    /// whether there is a reference at all; `srid` only says whether EPSG
    /// names it.
    pub crs: Option<String>,
    pub features: u64,
    pub catalog_id: Option<String>,
    pub fields: Vec<Field>,
    /// What the Esri definition blob says about it.
    pub definition: Definition,
    /// Whether the layer carries an ISO or FGDC metadata record.
    pub metadata: bool,
}

impl Table {
    pub fn geometry_name(&self) -> Option<String> {
        self.geometry.as_ref().map(GeometryDefinition::ogr_name)
    }
}

/// An entry in the geodatabase catalogue that verne has no reader for, kept so
/// the report can name what it could not look inside.
#[derive(Debug)]
pub struct CatalogItem {
    pub name: String,
    /// Root element of the definition, which is how the catalogue says what
    /// kind of item this is.
    pub kind: String,
    pub feature_dataset: Option<String>,
}

impl CatalogItem {
    pub fn is_parcel_fabric(&self) -> bool {
        self.kind == "DEParcelDataset"
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RuleErrors {
    pub errors: u64,
    pub exceptions: u64,
}

#[derive(Debug)]
pub struct RecordedErrors {
    pub by_rule_id: BTreeMap<i64, RuleErrors>,
    pub dirty_areas: u64,
}

#[derive(Debug)]
pub struct ScannedTopology {
    pub topology: Topology,
    // None when the topology has no TopologyID to name its T_<id>_* error classes
    pub recorded_errors: Option<RecordedErrors>,
}

#[derive(Debug, Default)]
pub struct Scan {
    pub tables: Vec<Table>,
    pub domains: Vec<FieldDomain>,
    pub relationships: Vec<Relationship>,
    pub catalog: Vec<CatalogItem>,
    pub topologies: Vec<ScannedTopology>,
}

impl Scan {
    pub fn user_tables(&self) -> impl Iterator<Item = &Table> {
        self.tables
            .iter()
            .filter(|table| table.role == TableRole::User)
    }

    pub fn table(&self, name: &str) -> Option<&Table> {
        self.tables.iter().find(|table| table.name == name)
    }

    pub fn table_by_class_id(&self, class_id: &str) -> Result<&Table, String> {
        // gdal gives several classes one DSID
        let found: Vec<&Table> = self
            .user_tables()
            .filter(|table| table.definition.dsid.as_deref() == Some(class_id))
            .collect();
        match found.as_slice() {
            [table] => Ok(table),
            [] => Err(format!(
                "no class of this geodatabase has the id {class_id}"
            )),
            [first, ..] => Err(format!(
                "{} classes of this geodatabase have the id {class_id}, {} among them, so verne cannot tell which one the rule is on",
                found.len(),
                first.name
            )),
        }
    }

    pub fn table_by_catalog_id(&self, catalog_id: &str) -> Option<&Table> {
        self.user_tables().find(|table| {
            table
                .catalog_id
                .as_deref()
                .is_some_and(|id| id.eq_ignore_ascii_case(catalog_id))
        })
    }

    /// Feature datasets, in the order the layers named them.
    pub fn feature_datasets(&self) -> Vec<(String, Vec<String>)> {
        let mut datasets: Vec<(String, Vec<String>)> = Vec::new();
        for table in self.user_tables() {
            let Some(name) = table.definition.feature_dataset() else {
                continue;
            };
            match datasets.iter_mut().find(|(held, _)| held == name) {
                Some((_, members)) => members.push(table.name.clone()),
                None => datasets.push((name.to_string(), vec![table.name.clone()])),
            }
        }
        datasets
    }

    /// Every `table.field` bound to this domain, in the order the tables came.
    pub fn domain_users(&self, domain: &str) -> Vec<String> {
        self.tables
            .iter()
            .flat_map(|table| {
                table
                    .fields
                    .iter()
                    .filter(move |field| field.domain.as_deref() == Some(domain))
                    .map(move |field| format!("{}.{}", table.name, field.name))
            })
            .collect()
    }
}

pub fn scan(geodatabase: &Geodatabase) -> Result<Scan, GdbError> {
    let mut scan = Scan::default();
    for name in geodatabase.all_tables() {
        let table = geodatabase.table(&name).map_err(|source| GdbError::Table {
            table: name.clone(),
            source,
        })?;
        let fields = table
            .fields
            .iter()
            .map(|field| Field {
                name: field.name.clone(),
                alias: field.alias.clone().filter(|alias| *alias != field.name),
                kind: field.ogr_type().to_string(),
                domain: field.domain.clone(),
                not_null: !field.nullable,
            })
            .collect();
        let crs = table
            .geometry
            .as_ref()
            .and_then(|geometry| geometry.crs.as_ref());
        let crs_name = table
            .geometry
            .as_ref()
            .and_then(|geometry| geometry.crs_name())
            .map(str::to_string);
        let role = role(&name);
        // only a user table has a definition worth reading: a system table has
        // none in the catalogue
        let (definition, metadata) = match role {
            TableRole::User => (
                geodatabase
                    .layer_definition(&name)
                    .map(definition::parse)
                    .unwrap_or_default(),
                geodatabase
                    .layer_metadata(&name)
                    .is_some_and(|record| !record.trim().is_empty()),
            ),
            TableRole::System | TableRole::Attachment | TableRole::TopologyErrors => {
                (Definition::default(), false)
            }
        };
        // a domain can have the name of a class
        let catalog_id = geodatabase
            .items()
            .iter()
            .find(|item| {
                item.name == name
                    && matches!(
                        item.definition
                            .as_deref()
                            .and_then(definition::root_element)
                            .as_deref(),
                        Some("DEFeatureClassInfo" | "DETableInfo")
                    )
            })
            .map(|item| item.uuid.clone());
        // geoplumb gives a compound reference the EPSG code of its horizontal part
        let is_compound = table
            .geometry
            .as_ref()
            .and_then(|geometry| geometry.wkt2().ok().flatten())
            .is_some_and(|wkt| wkt.starts_with("COMPOUNDCRS"));
        scan.tables.push(Table {
            srid: crs
                .filter(|_| !is_compound)
                .and_then(|crs| crs.epsg())
                .and_then(|code| i32::try_from(code).ok()),
            crs: crs_name,
            features: table.row_count() as u64,
            catalog_id,
            fields,
            definition,
            metadata,
            geometry: table.geometry,
            role,
            name,
        });
    }
    scan.domains = geodatabase.domains();
    scan.relationships = geodatabase.relationships();
    // the catalogue holds a row for everything above, domains included, so
    // anything already inventoried under its own name is not an item verne
    // failed to read
    let inventoried: Vec<&str> = scan
        .tables
        .iter()
        .map(|table| table.name.as_str())
        .chain(scan.domains.iter().map(|domain| domain.name.as_str()))
        .chain(
            scan.relationships
                .iter()
                .map(|relationship| relationship.name.as_str()),
        )
        .collect();
    scan.catalog = catalog(geodatabase, &inventoried);
    scan.topologies = topologies(geodatabase)?;
    Ok(scan)
}

fn topology_errors_class(name: &str) -> bool {
    let Some((id, kind)) = name
        .strip_prefix("T_")
        .and_then(|rest| rest.split_once('_'))
    else {
        return false;
    };
    !id.is_empty()
        && id.bytes().all(|byte| byte.is_ascii_digit())
        && matches!(
            kind,
            "DirtyAreas" | "PointErrors" | "LineErrors" | "PolyErrors"
        )
}

fn role(name: &str) -> TableRole {
    if name.starts_with("GDB_") {
        TableRole::System
    } else if name.ends_with("__ATTACH") {
        TableRole::Attachment
    } else if topology_errors_class(name) {
        TableRole::TopologyErrors
    } else {
        TableRole::User
    }
}

fn topologies(geodatabase: &Geodatabase) -> Result<Vec<ScannedTopology>, GdbError> {
    let mut scanned = Vec::new();
    for item in geodatabase.items() {
        let Some(xml) = item.definition.as_deref() else {
            continue;
        };
        if definition::root_element(xml).as_deref() != Some("DETopology") {
            continue;
        }
        let topology = topology::parse(xml);
        let recorded_errors = match &topology.topology_id {
            Some(id) => Some(recorded_errors(geodatabase, id)?),
            None => None,
        };
        scanned.push(ScannedTopology {
            topology,
            recorded_errors,
        });
    }
    Ok(scanned)
}

fn open_table(
    geodatabase: &Geodatabase,
    name: &str,
) -> Result<geoplumb::elements::filegdb::FileGdbTable, GdbError> {
    geodatabase.table(name).map_err(|source| GdbError::Table {
        table: name.to_string(),
        source,
    })
}

fn recorded_errors(
    geodatabase: &Geodatabase,
    topology_id: &str,
) -> Result<RecordedErrors, GdbError> {
    let mut counts: BTreeMap<i64, RuleErrors> = BTreeMap::new();
    let tables = geodatabase.all_tables();
    for kind in ["PointErrors", "LineErrors", "PolyErrors"] {
        let name = format!("T_{topology_id}_{kind}");
        if !tables.contains(&name) {
            continue;
        }
        let table = open_table(geodatabase, &name)?;
        let unreadable = |message: String| GdbError::Features {
            table: name.clone(),
            message,
        };
        let column = |field: &str| {
            table
                .fields
                .iter()
                .position(|candidate| candidate.name == field)
                .ok_or_else(|| unreadable(format!("the error class has no {field} field")))
        };
        let rule_column = column("TopoRuleID")?;
        let exception_column = column("IsException")?;
        for row in table.rows() {
            let row = row.map_err(|error| unreadable(error.to_string()))?;
            let integer = |index: usize| match row.values.get(index) {
                Some(FieldValue::Integer(number)) => Ok(*number),
                other => Err(unreadable(format!(
                    "row {} holds {other:?} where an integer belongs",
                    row.object_id
                ))),
            };
            let tally = counts.entry(integer(rule_column)?).or_default();
            match integer(exception_column)? {
                0 => tally.errors += 1,
                _ => tally.exceptions += 1,
            }
        }
    }
    let dirty_areas_class = format!("T_{topology_id}_DirtyAreas");
    let dirty_areas = match tables.contains(&dirty_areas_class) {
        true => open_table(geodatabase, &dirty_areas_class)?.row_count() as u64,
        false => 0,
    };
    Ok(RecordedErrors {
        by_rule_id: counts,
        dirty_areas,
    })
}

/// Catalogue entries verne has no reader for, by the root element of their
/// definition.
fn catalog(geodatabase: &Geodatabase, inventoried: &[&str]) -> Vec<CatalogItem> {
    geodatabase
        .items()
        .iter()
        .filter_map(|item| {
            let xml = item.definition.as_deref()?;
            let kind = definition::root_element(xml)?;
            if INTERPRETED_ROOTS.contains(&kind.as_str())
                || inventoried.contains(&item.name.as_str())
            {
                return None;
            }
            Some(CatalogItem {
                name: item.name.clone(),
                kind,
                feature_dataset: definition::parse(xml).feature_dataset().map(str::to_string),
            })
        })
        .collect()
}
