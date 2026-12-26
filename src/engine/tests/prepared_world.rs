//! Cancellation between the two largest records releases all decode charges.

use super::{PackageReader, Reader, resources};
use crate::engine::package::{archive, world};
use crate::map_compiler::prepared_package::{Package, Scene};
use std::sync::{Arc, atomic::Ordering};

#[test]
fn cancelling_inspection_before_props_releases_the_entire_budget() -> Result<(), String> {
    const LIMIT: u64 = 32 * 1024 * 1024;
    let fixture = Package::new(Scene::Ordinary)?;
    let mut reader =
        PackageReader::new(archive::open_file(&fixture.path)?).map_err(|e| e.to_string())?;
    let manifest = world::read_manifest(&mut reader)?;
    let budget = resources::DecodeBudget::with_test_limit(LIMIT);
    let _scope = resources::enter(Some(Arc::clone(&budget)));
    {
        let mut prepared = Reader::new(&mut reader, &manifest, "inspection")?;
        drop(prepared.mesh()?);
        budget.cancelled.store(true, Ordering::Release);
        let error = prepared
            .props()
            .err()
            .ok_or("Inspection ignored cancellation")?;
        assert!(error.contains("cancelled"), "{error}");
    }
    assert_eq!(
        budget.decoded.load(Ordering::Acquire),
        reader.entry_size(&manifest.world.mesh)?
    );
    budget.cancelled.store(false, Ordering::Release);
    drop(resources::allocation(
        usize::try_from(LIMIT).map_err(|e| e.to_string())?,
    )?);
    Ok(())
}
