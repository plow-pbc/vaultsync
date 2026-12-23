//! Bound the number of files libgit2 has to open when reading history.
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use git2::Repository;

/// Small batches work even on upgrade from a vault with thousands of packs.
/// Prefer small packs to avoid rewriting the whole history on every pass.
pub fn compact(dir: &Path) -> Result<()> {
    loop {
        let mut packs = Vec::new();
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path
                .file_stem()
                .is_some_and(|s| s.as_encoded_bytes().starts_with(b"pack-"))
                && path.extension().is_some_and(|e| e == "idx")
                && !path.with_extension("keep").try_exists()?
            {
                let pack = path.with_extension("pack");
                packs.push((pack.metadata()?.len(), pack));
            }
        }
        if packs.len() <= 64 {
            return Ok(());
        }
        packs.sort_unstable();
        consolidate(dir, &packs[..32])?;
    }
}

/// Isolate both sides so verification cannot read through to an old pack.
/// Include every object, even those not reachable from a ref.
fn consolidate(dir: &Path, packs: &[(u64, PathBuf)]) -> Result<()> {
    let tmp = tempfile::tempdir_in(dir)?;
    let source = Repository::init_bare(tmp.path().join("source"))?;
    let dest = Repository::init_bare(tmp.path().join("dest"))?;
    let input = source.path().join("objects/pack");
    for (_, pack) in packs {
        for ext in ["pack", "idx"] {
            let file = pack.with_extension(ext);
            fs::hard_link(&file, input.join(file.file_name().unwrap()))?;
        }
    }
    let mut ids = Vec::new();
    source.odb()?.foreach(|id| {
        ids.push(*id);
        true
    })?;
    anyhow::ensure!(!ids.is_empty(), "no objects found in input packs");
    let mut builder = source.packbuilder()?;
    for &id in &ids {
        builder.insert_object(id, None)?;
    }
    let output = dest.path().join("objects/pack");
    builder.write(&output, 0)?;
    let name = format!("pack-{}", builder.name()?.context("missing pack name")?);
    let replacement = dest.odb()?;
    for id in ids {
        replacement.read(id)?;
    }

    // Publish the index last. Until both files are durable the originals stay.
    for ext in ["pack", "idx"] {
        let file = output.join(&name).with_extension(ext);
        File::open(&file)?.sync_all()?;
        fs::rename(file, dir.join(&name).with_extension(ext))?;
    }
    File::open(dir)?.sync_all()?;
    for (_, pack) in packs {
        if *pack != dir.join(&name).with_extension("pack")
            && !pack.with_extension("keep").try_exists()?
        {
            fs::remove_file(pack.with_extension("idx"))?;
            fs::remove_file(pack)?;
        }
    }
    Ok(())
}

#[test]
fn bad_index_leaves_originals_in_place() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let pack = dir.path().join("pack-broken.pack");
    let index = pack.with_extension("idx");
    fs::write(&pack, b"original")?;
    fs::write(&index, b"broken")?;
    assert!(consolidate(dir.path(), &[(8, pack.clone())]).is_err());
    assert_eq!(fs::read(pack)?, b"original");
    assert_eq!(fs::read(index)?, b"broken");
    Ok(())
}
