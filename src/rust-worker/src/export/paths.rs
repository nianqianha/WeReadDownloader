use super::layout::{self, metadata_json, single_link};
use crate::error::{EResult, EngErr};
use crate::util::{is_redirect, plain_dir_exists};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

fn conflict(path: &Path) -> EngErr {
    EngErr::Msg(format!(
        "Cannot safely reuse {}. Keep the existing files and choose another output directory.",
        path.display()
    ))
}

fn check_entries(dir: &Path, mut allowed: impl FnMut(&str, bool) -> EResult<bool>) -> EResult<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = entry.metadata()?;
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(|| conflict(&path))?;
        if is_redirect(&meta)
            || !(meta.is_dir() || meta.is_file() && single_link(&path)?)
            || !allowed(name, meta.is_dir())?
        {
            return Err(conflict(&path));
        }
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct Checkpoint {
    pub state: Value,
    pub chapters: Vec<PathBuf>,
}

pub(crate) fn workspace_state(dir: &Path, book_id: &str) -> EResult<Option<Checkpoint>> {
    if !plain_dir_exists(dir)? {
        return Ok(None);
    }
    let mut state = metadata_json(&dir.join("state.json")).ok_or_else(|| conflict(dir))?;
    if state["book_id"] != book_id {
        return Err(conflict(dir));
    }
    let layout = layout::Workspace::read(dir, &state).ok_or_else(|| conflict(dir))?;
    layout::check_guard(dir)?;
    layout::stale_lock(dir, book_id)?;
    let mut chapters = Vec::new();
    check_entries(dir, |name, is_dir| {
        if is_dir {
            if !layout::work_subdir(name) {
                return Ok(false);
            }
            check_entries(&dir.join(name), |file, nested| {
                if nested || !layout.allows(dir, name, file) {
                    return Ok(false);
                }
                if name == "images" && file != "note-badge.png" {
                    let path = dir.join(name).join(file);
                    let digest = file_digest(&path)?;
                    if state["image_files"].get(file).is_some()
                        && state["image_files"][file]["sha256"] != digest
                    {
                        return Ok(false);
                    }
                    super::assets::record(&mut state, &path, &digest)?;
                }
                Ok(true)
            })?;
            return Ok(true);
        }
        if !layout.allows(dir, "", name) {
            return Ok(false);
        }
        if name.starts_with("chapter-") && !name.ends_with(".part") {
            chapters.push(dir.join(name));
        }
        Ok(true)
    })?;
    Ok(Some(Checkpoint { state, chapters }))
}

pub(crate) fn package_manifest(dir: &Path, book_id: &str) -> EResult<Option<Value>> {
    if !plain_dir_exists(dir)? {
        return Ok(None);
    }
    let manifest = metadata_json(&dir.join("manifest.json")).ok_or_else(|| conflict(dir))?;
    if manifest["book_id"] != book_id || !layout::valid_manifest(dir, &manifest) {
        return Err(conflict(dir));
    }
    check_entries(dir, |name, is_dir| {
        if is_dir || !layout::package_file(dir, name, &manifest) {
            return Ok(false);
        }
        if manifest["epub"] != name {
            return Ok(true);
        }
        let path = dir.join(name);
        if layout::matches_epub(&path, &manifest) && digest_matches(&path, &manifest)? {
            return Ok(true);
        }
        let pending = &manifest["pending_epub"];
        Ok(pending["epub"] == name
            && pending["epub_size"].is_u64()
            && pending["epub_sha256"].is_string()
            && layout::matches_epub(&path, pending)
            && digest_matches(&path, pending)?)
    })?;
    Ok(Some(manifest))
}

// The first visible version must already carry a manifest, even after a hard stop.
pub(crate) fn publish_manifest(work: &Path, package: &Path, json: &str) -> EResult<()> {
    let stage = work.join("publish");
    let manifest: Value = serde_json::from_str(json)?;
    let id = manifest["book_id"].as_str().ok_or_else(|| conflict(work))?;
    if plain_dir_exists(&stage)? {
        check_entries(&stage, |name, nested| {
            Ok(!nested && layout::publish_file(&stage, name, id))
        })?;
    }
    crate::util::secure_dir(&stage)?;
    crate::util::atomic_text(&stage.join("manifest.json"), json)?;
    crate::util::publish_new(&stage, package)?;
    Ok(())
}

// Check both siblings before changing permissions or replacing stale locks.
pub(crate) fn prepare_workspace(
    dir: &Path,
    package: &Path,
    book_id: &str,
    seed: &Value,
) -> EResult<(Checkpoint, crate::engine::ExportLock)> {
    let previous = workspace_state(dir, book_id)?;
    package_manifest(package, book_id)?;
    if previous.is_none() {
        let stage = crate::util::unique_temp_sibling(dir);
        fs::create_dir(&stage)?;
        crate::util::secure_dir(&stage)?;
        if seed["book_id"] != book_id || layout::Workspace::read(&stage, seed).is_none() {
            return Err(conflict(dir));
        }
        crate::util::write_new_file(&stage.join("state.json"), &serde_json::to_vec(seed)?)?;
        crate::util::publish_new(&stage, dir)?;
    }
    let lock = crate::engine::acquire_export_lock(dir, book_id)?;
    if previous.is_some() {
        crate::util::secure_dir(dir)?;
    }
    Ok((previous.unwrap_or_default(), lock))
}

use layout::digest_matches;
pub(crate) use layout::file_digest;

// Keep both identities until the replacement and its review file are in place.
pub(crate) fn stage_replacement(dir: &Path, previous: &Value, next: &Value) -> EResult<bool> {
    let mut staging = previous.clone();
    let path = dir.join(previous["epub"].as_str().ok_or_else(|| conflict(dir))?);
    let replacing = path.try_exists()?;
    if replacing {
        let pending = &previous["pending_epub"];
        let current = layout::matches_epub(&path, previous);
        let interrupted = layout::matches_epub(&path, pending);
        if !current && !interrupted {
            return Err(conflict(&path));
        }
        let actual = file_digest(&path)?;
        if interrupted && pending["epub_sha256"] == actual {
            staging["epub_size"] = pending["epub_size"].clone();
        } else if !current
            || previous
                .get("epub_sha256")
                .is_some_and(|digest| digest != &actual)
        {
            return Err(conflict(&path));
        }
        staging["epub_sha256"] = Value::String(actual);
    }
    staging["pending_epub"] = serde_json::json!({"epub":next["epub"],"title":next["title"],"epub_size":next["epub_size"],"epub_sha256":next["epub_sha256"]});
    crate::util::atomic_text(
        &dir.join("manifest.json"),
        &serde_json::to_string_pretty(&staging)?,
    )?;
    Ok(replacing)
}
