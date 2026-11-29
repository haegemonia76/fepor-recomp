//! The American version (GFEE01, ADR 0072): its table row, its per-version addresses, and that the EU-keyed data
//! is not applied to it. No game bytes are involved.

use std::path::Path;

use fepor_core::{memcard, native, version};

#[test]
fn the_american_row_is_known_and_its_hash_is_enforced() {
    let v = version::lookup("GFEE01").expect("GFEE01 is in the table");
    assert_eq!(v.dol_sha1.len(), 40);
    assert_ne!(v.dol_sha1, version::lookup("GFEP01").unwrap().dol_sha1);
    assert_ne!(v.dol_sha1, version::lookup("GFEJ01").unwrap().dol_sha1);
    assert!(matches!(
        version::check("GFEE01", b"not a dol").unwrap_err(),
        version::VersionError::HashMismatch { .. }
    ));
}

#[test]
fn the_american_sdk_addresses_are_its_own() {
    let us = version::lookup("GFEE01").unwrap().analysis_defaults();
    let eu = version::lookup("GFEP01").unwrap().analysis_defaults();
    let jp = version::lookup("GFEJ01").unwrap().analysis_defaults();
    assert_eq!(us.hle.len(), eu.hle.len());
    assert!(us.hle.iter().any(|h| h.name == "OSLoadContext" && h.unwinds));
    for h in &us.hle {
        assert!(eu.hle.iter().chain(&jp.hle).all(|o| o.addr != h.addr), "{} shared with another version", h.name);
    }
    // the resume point of OSLoadContext is the American OSSaveContext
    let save = us.hle.iter().find(|h| h.name == "OSSaveContext").unwrap().addr;
    assert_eq!(us.hle.iter().find(|h| h.name == "OSLoadContext").unwrap().resumes_at, Some(save));
}

#[test]
fn eu_shipped_addresses_are_not_applied_to_the_american_game() {
    let none = Path::new("/nonexistent");
    let (c, e) = native::load("GFEE01", none);
    assert!(e.is_none());
    assert!(c.is_empty(), "no shipped cheat for GFEE01");
    let (d, e) = native::load_character("GFEE01", none);
    assert!(e.is_none());
    assert!(d.is_none());
}

#[test]
fn the_american_card_is_the_usa_one() {
    assert_eq!(memcard::region_of("GFEE01"), "USA");
    assert_eq!(memcard::region_of("GFEP01"), "EUR");
}
