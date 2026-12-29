//! The client's printers.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Printer {
    pub id: u32,
    pub name: String,
    /// Of Windows.
    pub driver: String,
    pub is_default: bool,
    /// It can print XPS, whatever its driver is.
    pub accepts_xps: bool,
}
