//! One pass over the geodatabase, tallying what it holds. No verdicts here.

use geoplumb::elements::filegdb::GeometryDefinition;
use geoplumb::elements::{FieldDomain, Geodatabase, Relationship};

use crate::definition::{self, Definition};
use crate::source::GdbError;

/// Definition roots verne inventories in a row of their own, so anything else
/// in the catalogue is an item it cannot interpret.
const INTERPRETED_ROOTS: &[&str] = &[
    "DEWorkspace",
    "DEFeatureDataset",
    "DEFeatureClassInfo",
    "DETableInfo",
    "DERelationshipClassInfo",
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
}

#[derive(Debug, Default)]
pub struct Scan {
    pub tables: Vec<Table>,
    pub domains: Vec<FieldDomain>,
    pub relationships: Vec<Relationship>,
    pub catalog: Vec<CatalogItem>,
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
            TableRole::System | TableRole::Attachment => (Definition::default(), false),
        };
        scan.tables.push(Table {
            srid: crs
                .and_then(|crs| crs.epsg())
                .and_then(|code| i32::try_from(code).ok()),
            crs: crs_name,
            features: table.row_count() as u64,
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
    Ok(scan)
}

fn role(name: &str) -> TableRole {
    if name.starts_with("GDB_") {
        TableRole::System
    } else if name.ends_with("__ATTACH") {
        TableRole::Attachment
    } else {
        TableRole::User
    }
}

/// Catalogue entries verne has no reader for, by the root element of their
/// definition.
fn catalog(geodatabase: &Geodatabase, inventoried: &[&str]) -> Vec<CatalogItem> {
    geodatabase
        .items()
        .iter()
        .filter_map(|item| {
            let kind = definition::root_element(item.definition.as_deref()?)?;
            if INTERPRETED_ROOTS.contains(&kind.as_str())
                || inventoried.contains(&item.name.as_str())
            {
                return None;
            }
            Some(CatalogItem {
                name: item.name.clone(),
                kind,
            })
        })
        .collect()
}
