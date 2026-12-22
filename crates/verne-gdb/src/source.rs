use std::path::{Path, PathBuf};

use geoplumb::elements::Geodatabase;
use verne_core::{Item, RowCheckError, Source, SourceDescription};

use crate::{scan, verdict};

#[derive(Debug, thiserror::Error)]
pub enum GdbError {
    #[error("{0} is not a directory, and a file geodatabase is a directory of tables")]
    NotADirectory(String),
    #[error("cannot open {path}: {source}")]
    Open {
        path: String,
        #[source]
        source: geoplumb::error::Error,
    },
    #[error("cannot read the table {table}: {source}")]
    Table {
        table: String,
        #[source]
        source: geoplumb::error::Error,
    },
    #[error(
        "the geodatabase holds no tables at all; an empty inventory must not be mistaken for a clean source"
    )]
    NothingFound,
    #[error("cannot write the GeoPackage at {path}: {source}")]
    Convert {
        path: String,
        #[source]
        source: geoplumb::error::Error,
    },
    #[error("cannot read the features of {table}: {message}")]
    Features { table: String, message: String },
    #[error("cannot check the extracted rows: {0}")]
    Rows(#[from] RowCheckError),
    #[error("cannot write {path}: {source}")]
    Write {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

/// A file geodatabase on disk, opened for reading and nothing else.
pub struct GdbSource {
    path: PathBuf,
    pub(crate) geodatabase: Geodatabase,
}

impl GdbSource {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, GdbError> {
        let path = path.as_ref().to_path_buf();
        if !path.is_dir() {
            return Err(GdbError::NotADirectory(path.display().to_string()));
        }
        let geodatabase = Geodatabase::open(&path).map_err(|source| GdbError::Open {
            path: path.display().to_string(),
            source,
        })?;
        Ok(GdbSource { path, geodatabase })
    }
}

impl Source for GdbSource {
    type Error = GdbError;

    fn describe(&self) -> SourceDescription {
        let tables = self.geodatabase.all_tables().len();
        SourceDescription::new("Esri file geodatabase", self.path.display().to_string())
            .with_detail(format!("{tables} tables, read with geoplumb"))
    }

    fn inventory(&self) -> Result<Vec<Item>, Self::Error> {
        let scan = scan::scan(&self.geodatabase)?;
        let items = verdict::items(&scan);
        if items.is_empty() {
            return Err(GdbError::NothingFound);
        }
        Ok(items)
    }
}
