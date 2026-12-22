//! Esri file geodatabase inventory, read-only, through geoplumb's file
//! geodatabase reader. verne never loads Esri's FileGDB SDK.

/// The Esri layer definition XML, which the reader hands over without reading
/// it, so this is plain XML work.
pub mod definition;

mod extract;
mod features;
mod scan;
mod source;
pub mod topology;
mod verdict;

pub use extract::Extraction;
pub use source::{GdbError, GdbSource};
