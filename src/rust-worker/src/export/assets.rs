use super::layout;
use crate::error::{EResult, EngErr};
use crate::util::{plain_dir_exists, secure_dir, unique_temp_sibling, write_new_file};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

fn changed() -> EngErr {
    EngErr::Msg("Checkpoint image changed or cannot be verified".into())
}

pub(crate) fn record(state: &mut Value, path: &Path, digest: &str) -> EResult<()> {
    let name = path
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or_else(changed)?;
    let stamp = layout::image_stamp(path).ok_or_else(changed)?;
    state["image_files"][name] = json!({"stamp":stamp,"sha256":digest});
    Ok(())
}

// Keep new bytes outside .work until their identity is durable. Use a
// sibling so publication is a no-replace rename on the same volume.
pub(crate) struct Downloads(PathBuf);

impl Downloads {
    pub(crate) fn begin(work: &Path, imgs: &mut crate::images::ImageState) -> EResult<Self> {
        let dir = unique_temp_sibling(&work.with_file_name("weread-images"));
        fs::create_dir(&dir)?;
        let stage = Self(dir);
        secure_dir(&stage.0)?;
        fs::create_dir(stage.0.join("images"))?;
        // Preserve ImageState.used, which was populated from the real checkpoint.
        imgs.root = stage.0.clone();
        Ok(stage)
    }
}

impl Drop for Downloads {
    fn drop(&mut self) {
        if !plain_dir_exists(&self.0).unwrap_or(false) {
            return;
        }
        for name in ["images", "incoming"] {
            let dir = self.0.join(name);
            if plain_dir_exists(&dir).unwrap_or(false) {
                let _ = fs::remove_dir(dir);
            }
        }
        let _ = fs::remove_dir(&self.0);
    }
}

pub(crate) fn save_downloads(
    imgs: &crate::images::ImageState,
    state: &mut Value,
    state_path: &Path,
) -> EResult<()> {
    let source = imgs.root.join("images");
    let dest = state_path.parent().ok_or_else(changed)?.join("images");
    if !plain_dir_exists(&source)? || !plain_dir_exists(&dest)? {
        return Err(changed());
    }
    let mut pending = Vec::new();
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name().into_string().map_err(|_| changed())?;
        if layout::image_stamp(&path).is_none() {
            return Err(changed());
        }
        let digest = super::paths::file_digest(&path)?;
        if imgs.digests.get(&digest) != Some(&name) || dest.join(&name).try_exists()? {
            return Err(changed());
        }
        record(state, &path, &digest)?;
        pending.push((path, dest.join(name)));
    }
    if !pending.is_empty() {
        crate::util::atomic_text(state_path, &serde_json::to_string(state)?)?;
        for (from, to) in pending {
            crate::util::publish_new(&from, &to)?;
        }
    }
    Ok(())
}

// The EPUB writer enumerates every file it sees. Give it a private snapshot,
// never the checkpoint directory. Only remove our own unchanged copies.
pub(crate) struct Assets {
    pub dir: PathBuf,
    copied: HashMap<String, String>,
}
impl Assets {
    pub(crate) fn prepare(
        images: &Path,
        bodies: &[PathBuf],
        state: &Value,
        notes: bool,
    ) -> EResult<Self> {
        if !plain_dir_exists(images)? {
            return Err(changed());
        }
        let dir = unique_temp_sibling(&std::env::temp_dir().join("weread-assets"));
        fs::create_dir(&dir)?;
        let mut assets = Self {
            dir,
            copied: HashMap::new(),
        };
        secure_dir(&assets.dir)?;
        let mut refs = HashSet::new();
        for path in bodies {
            if layout::image_stamp(path).is_none() {
                return Err(changed());
            }
            refs.extend(layout::image_references(&fs::read_to_string(path)?).map(str::to_owned));
        }
        for entry in fs::read_dir(images)? {
            let entry = entry?;
            let name = entry.file_name().into_string().map_err(|_| changed())?;
            if !refs.contains(&name) || name == "note-badge.png" {
                continue;
            }
            let path = entry.path();
            let record = &state["image_files"][&name];
            let stamp = layout::image_stamp(&path).ok_or_else(changed)?;
            if record["stamp"] != stamp
                || stamp[0].as_u64().unwrap_or(u64::MAX) > crate::images::IMAGE_LIMIT as u64
            {
                return Err(changed());
            }
            let bytes = fs::read(path)?;
            let digest = crate::appendix::sha256_hex(&bytes);
            if record["sha256"] != digest {
                return Err(changed());
            }
            assets.add(name, &bytes, digest)?;
        }
        if notes {
            let badge = layout::note_badge();
            assets.add(
                "note-badge.png".into(),
                &badge,
                crate::appendix::sha256_hex(&badge),
            )?;
        }
        Ok(assets)
    }
    fn add(&mut self, name: String, bytes: &[u8], digest: String) -> EResult<()> {
        write_new_file(&self.dir.join(&name), bytes)?;
        self.copied.insert(name, digest);
        Ok(())
    }
}
impl Drop for Assets {
    fn drop(&mut self) {
        if !plain_dir_exists(&self.dir).unwrap_or(false) {
            return;
        }
        for (name, digest) in &self.copied {
            let path = self.dir.join(name);
            if layout::image_stamp(&path).is_some()
                && super::paths::file_digest(&path).is_ok_and(|h| h == *digest)
            {
                let _ = fs::remove_file(path);
            }
        }
        let _ = fs::remove_dir(&self.dir);
    }
}
