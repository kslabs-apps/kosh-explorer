//! In-memory mock filesystem + real temp-disk `Fs` (guarded to `aiDevTest`) for testing F1–F18.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use kosh_core::fsys::{Bin, Entry, FileId, Fs, Kind, Meta, ReparseKind, Tick, Volume};
use ks_utility::sha256::Sha256;

#[derive(Clone, Debug)]
pub struct Node {
    pub kind: Kind,
    pub data: Vec<u8>,
    pub target: Option<PathBuf>,
    pub modified: SystemTime,
    pub readonly: bool,
    pub id: FileId,
    pub cloud_only: bool,
    pub reparse: ReparseKind,
    pub locked: bool,
    pub denied: bool,
}

#[derive(Default)]
pub struct MockState {
    pub nodes: BTreeMap<PathBuf, Node>,
    pub volumes: HashMap<u64, Volume>,
    pub path_vol: BTreeMap<PathBuf, u64>,
    pub bins: HashMap<u64, Bin>,
    pub recycled: Vec<PathBuf>,
    pub removed_links: Vec<(PathBuf, ReparseKind)>,
    pub temp_names_seen: Vec<String>,
    pub sync_calls: usize,
    pub uncached_hash_calls: usize,
    pub next_id: u128,
    /// Optional fault injections.
    pub fail_full_after: Option<usize>,
    pub fail_drive_removed_on: Option<PathBuf>,
    pub corrupt_uncached_read: bool,
    pub mutate_source_during_copy: Option<(PathBuf, Vec<u8>)>,
    pub fail_symlink_1314: bool,
    pub fail_direct_case_rename: bool,
    pub hydrate_attempted: Vec<PathBuf>,
    pub rename_log: Vec<(PathBuf, PathBuf)>,
    pub replace_fails_on: Option<PathBuf>,
}

pub struct MockFs {
    pub state: Mutex<MockState>,
}

impl Default for MockFs {
    fn default() -> Self {
        Self { state: Mutex::new(MockState { next_id: 1, ..MockState::default() }) }
    }
}

impl MockFs {
    pub fn add_volume(&self, root: &str, vol: Volume, bin: Bin) {
        let mut s = self.state.lock().unwrap();
        let id = vol.id;
        s.volumes.insert(id, vol);
        s.bins.insert(id, bin);
        s.path_vol.insert(PathBuf::from(root), id);
        let fid = s.next_id;
        s.next_id += 1;
        s.nodes.insert(
            PathBuf::from(root),
            Node {
                kind: Kind::Folder,
                data: Vec::new(),
                target: None,
                modified: SystemTime::UNIX_EPOCH,
                readonly: false,
                id: FileId { volume: id, file: fid },
                cloud_only: false,
                reparse: ReparseKind::None,
                locked: false,
                denied: false,
            },
        );
    }

    fn vol_id_for(s: &MockState, path: &Path) -> io::Result<u64> {
        let mut best: Option<(&PathBuf, u64)> = None;
        for (root, &id) in &s.path_vol {
            if path.starts_with(root)
                && best.is_none_or(|(b, _)| root.as_os_str().len() > b.as_os_str().len())
            {
                best = Some((root, id));
            }
        }
        best.map(|(_, id)| id).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no volume"))
    }

    pub fn mkdir(&self, path: &str) {
        let mut s = self.state.lock().unwrap();
        let p = PathBuf::from(path);
        let vol = Self::vol_id_for(&s, &p).unwrap();
        let fid = s.next_id;
        s.next_id += 1;
        s.nodes.insert(
            p,
            Node {
                kind: Kind::Folder,
                data: Vec::new(),
                target: None,
                modified: SystemTime::UNIX_EPOCH,
                readonly: false,
                id: FileId { volume: vol, file: fid },
                cloud_only: false,
                reparse: ReparseKind::None,
                locked: false,
                denied: false,
            },
        );
    }

    pub fn put_file(&self, path: &str, data: &[u8], readonly: bool, cloud_only: bool) {
        let mut s = self.state.lock().unwrap();
        let p = PathBuf::from(path);
        let vol = Self::vol_id_for(&s, &p).unwrap();
        let fid = s.next_id;
        s.next_id += 1;
        s.nodes.insert(
            p,
            Node {
                kind: Kind::File,
                data: data.to_vec(),
                target: None,
                modified: SystemTime::UNIX_EPOCH,
                readonly,
                id: FileId { volume: vol, file: fid },
                cloud_only,
                reparse: ReparseKind::None,
                locked: false,
                denied: false,
            },
        );
    }

    pub fn put_link(&self, path: &str, target: &str, reparse: ReparseKind) {
        let mut s = self.state.lock().unwrap();
        let p = PathBuf::from(path);
        let vol = Self::vol_id_for(&s, &p).unwrap();
        let fid = s.next_id;
        s.next_id += 1;
        s.nodes.insert(
            p,
            Node {
                kind: Kind::Link,
                data: Vec::new(),
                target: Some(PathBuf::from(target)),
                modified: SystemTime::UNIX_EPOCH,
                readonly: false,
                id: FileId { volume: vol, file: fid },
                cloud_only: false,
                reparse,
                locked: false,
                denied: false,
            },
        );
    }

    pub fn add_hard_link(&self, existing: &str, alias: &str) {
        let mut s = self.state.lock().unwrap();
        let node = s.nodes.get(Path::new(existing)).unwrap().clone();
        s.nodes.insert(PathBuf::from(alias), node);
    }

    pub fn exists(&self, path: &str) -> bool {
        self.state.lock().unwrap().nodes.contains_key(Path::new(path))
    }

    pub fn read(&self, path: &str) -> Option<Vec<u8>> {
        self.state.lock().unwrap().nodes.get(Path::new(path)).map(|n| n.data.clone())
    }

    pub fn lookup_ci(s: &MockState, path: &Path) -> Option<PathBuf> {
        if s.nodes.contains_key(path) {
            return Some(path.to_path_buf());
        }
        let vol = Self::vol_id_for(s, path).ok()?;
        let ci = s.volumes.get(&vol)?.case_insensitive;
        if !ci {
            return None;
        }
        let want = path.to_string_lossy().to_lowercase();
        s.nodes.keys().find(|k| k.to_string_lossy().to_lowercase() == want).cloned()
    }
}

impl Fs for MockFs {
    fn meta(&self, path: &Path) -> io::Result<Meta> {
        let s = self.state.lock().unwrap();
        let key = Self::lookup_ci(&s, path).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let n = &s.nodes[&key];
        Ok(Meta {
            kind: n.kind,
            len: n.data.len() as u64,
            modified: Some(n.modified),
            readonly: n.readonly,
            mode: None,
            id: Some(n.id),
            cloud_only: n.cloud_only,
            reparse: n.reparse,
        })
    }

    fn list(&self, folder: &Path) -> io::Result<Vec<Entry>> {
        let s = self.state.lock().unwrap();
        let key = Self::lookup_ci(&s, folder).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let node = &s.nodes[&key];
        if node.denied {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        let mut out = Vec::new();
        for (p, n) in &s.nodes {
            if p.parent() == Some(&key) {
                out.push(Entry {
                    name: p.file_name().unwrap().to_os_string(),
                    kind: n.kind,
                    len: n.data.len() as u64,
                    modified: 0,
                    hidden: false,
                    to_folder: n.kind == Kind::Folder,
                    cloud_only: n.cloud_only,
                    readonly: n.readonly,
                    reparse: n.reparse,
                });
            }
        }
        Ok(out)
    }

    fn real_path(&self, path: &Path) -> io::Result<PathBuf> {
        let s = self.state.lock().unwrap();
        let mut cur = path.to_path_buf();
        for _ in 0..8 {
            let key = Self::lookup_ci(&s, &cur).unwrap_or(cur.clone());
            if let Some(n) = s.nodes.get(&key)
                && n.kind == Kind::Link
                && let Some(t) = &n.target
            {
                cur = t.clone();
                continue;
            }
            return Ok(key);
        }
        Ok(cur)
    }

    fn volume(&self, path: &Path) -> io::Result<Volume> {
        let s = self.state.lock().unwrap();
        let id = Self::vol_id_for(&s, path)?;
        s.volumes.get(&id).cloned().ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn create_folder(&self, path: &Path) -> io::Result<()> {
        let mut s = self.state.lock().unwrap();
        if Self::lookup_ci(&s, path).is_some() {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        let vol = Self::vol_id_for(&s, path)?;
        let fid = s.next_id;
        s.next_id += 1;
        s.nodes.insert(
            path.to_path_buf(),
            Node {
                kind: Kind::Folder,
                data: Vec::new(),
                target: None,
                modified: SystemTime::UNIX_EPOCH,
                readonly: false,
                id: FileId { volume: vol, file: fid },
                cloud_only: false,
                reparse: ReparseKind::None,
                locked: false,
                denied: false,
            },
        );
        Ok(())
    }

    fn copy_file_hashed(&self, from: &Path, to: &Path, tick: Tick) -> io::Result<[u8; 32]> {
        let mut s = self.state.lock().unwrap();
        if let Some(name) = to.file_name() {
            s.temp_names_seen.push(name.to_string_lossy().into_owned());
        }
        if s.fail_drive_removed_on.as_deref() == Some(from) || s.fail_drive_removed_on.as_deref() == Some(to) {
            return Err(io::Error::from(io::ErrorKind::NotConnected));
        }
        if Self::lookup_ci(&s, to).is_some() {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        let from_key = Self::lookup_ci(&s, from).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let src = s.nodes[&from_key].clone();
        if src.locked {
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        if src.denied {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        if src.cloud_only {
            s.hydrate_attempted.push(from.to_path_buf());
        }
        let dst_vol = Self::vol_id_for(&s, to)?;
        if let Some(limit) = s.fail_full_after
            && src.data.len() > limit
        {
            if let Some(v) = s.volumes.get_mut(&dst_vol) {
                v.free = 0;
            }
            return Err(io::Error::from(io::ErrorKind::StorageFull));
        }
        let mut hasher = Sha256::new();
        let mut written = Vec::with_capacity(src.data.len());
        for chunk in src.data.chunks(4) {
            hasher.update(chunk);
            written.extend_from_slice(chunk);
            if !tick(written.len() as u64) {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
        }
        let digest = hasher.finish();

        if let Some((ref mut_p, ref new_data)) = s.mutate_source_during_copy.clone()
            && mut_p == &from_key
            && let Some(sn) = s.nodes.get_mut(&from_key)
        {
            sn.data = new_data.clone();
        }

        let fid = s.next_id;
        s.next_id += 1;
        s.nodes.insert(
            to.to_path_buf(),
            Node {
                kind: Kind::File,
                data: written,
                target: None,
                modified: src.modified,
                readonly: false,
                id: FileId { volume: dst_vol, file: fid },
                cloud_only: false,
                reparse: ReparseKind::None,
                locked: false,
                denied: false,
            },
        );
        if let Some(v) = s.volumes.get_mut(&dst_vol) {
            v.free = v.free.saturating_sub(src.data.len() as u64);
        }
        Ok(digest)
    }

    fn sync_and_hash_uncached(&self, path: &Path, _tick: Tick) -> io::Result<[u8; 32]> {
        let mut s = self.state.lock().unwrap();
        s.sync_calls += 1;
        s.uncached_hash_calls += 1;
        let key = Self::lookup_ci(&s, path).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let data = &s.nodes[&key].data;
        let mut hasher = Sha256::new();
        hasher.update(data);
        let mut digest = hasher.finish();
        if s.corrupt_uncached_read {
            digest[0] ^= 0xFF;
        }
        Ok(digest)
    }

    fn copy_link(&self, from: &Path, to: &Path) -> io::Result<()> {
        let mut s = self.state.lock().unwrap();
        if s.fail_symlink_1314 {
            return Err(io::Error::from_raw_os_error(1314));
        }
        let key = Self::lookup_ci(&s, from).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let mut node = s.nodes[&key].clone();
        let vol = Self::vol_id_for(&s, to)?;
        let fid = s.next_id;
        s.next_id += 1;
        node.id = FileId { volume: vol, file: fid };
        s.nodes.insert(to.to_path_buf(), node);
        Ok(())
    }

    fn finish(&self, path: &Path, like: &Meta) -> io::Result<()> {
        let mut s = self.state.lock().unwrap();
        s.sync_calls += 1;
        let key = Self::lookup_ci(&s, path).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let n = s.nodes.get_mut(&key).unwrap();
        if let Some(m) = like.modified {
            n.modified = m;
        }
        n.readonly = like.readonly;
        Ok(())
    }

    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        let mut s = self.state.lock().unwrap();
        let from_key = Self::lookup_ci(&s, from).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        if Self::lookup_ci(&s, to).is_some() {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        let v1 = Self::vol_id_for(&s, &from_key)?;
        let v2 = Self::vol_id_for(&s, to)?;
        if v1 != v2 {
            return Err(io::Error::from(io::ErrorKind::CrossesDevices));
        }
        s.rename_log.push((from_key.clone(), to.to_path_buf()));
        let node = s.nodes.remove(&from_key).unwrap();
        let is_folder = node.kind == Kind::Folder;
        s.nodes.insert(to.to_path_buf(), node);
        if is_folder {
            let children: Vec<(PathBuf, Node)> = s
                .nodes
                .keys()
                .filter_map(|k| k.strip_prefix(&from_key).ok().filter(|rel| !rel.as_os_str().is_empty()).map(|rel| (k.clone(), rel.to_path_buf())))
                .collect::<Vec<_>>()
                .into_iter()
                .map(|(old_k, rel)| (to.join(rel), s.nodes.remove(&old_k).unwrap()))
                .collect();
            for (new_k, child) in children {
                s.nodes.insert(new_k, child);
            }
        }
        Ok(())
    }

    fn replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        let mut s = self.state.lock().unwrap();
        if s.replace_fails_on.as_deref() == Some(to) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        let from_key = Self::lookup_ci(&s, from).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let case_only = from_key != to && from_key.to_string_lossy().to_lowercase() == to.to_string_lossy().to_lowercase();
        if case_only && s.fail_direct_case_rename {
            return Err(io::Error::from(io::ErrorKind::Unsupported));
        }
        let node = s.nodes.remove(&from_key).unwrap();
        if let Some(old_key) = Self::lookup_ci(&s, to) {
            if s.nodes[&old_key].readonly {
                // Put source back; caller must clear readonly after F14!
                s.nodes.insert(from_key, node);
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
            s.nodes.remove(&old_key);
        }
        s.rename_log.push((from_key, to.to_path_buf()));
        s.nodes.insert(to.to_path_buf(), node);
        Ok(())
    }

    fn set_readonly(&self, path: &Path, readonly: bool) -> io::Result<()> {
        let mut s = self.state.lock().unwrap();
        let key = Self::lookup_ci(&s, path).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        s.nodes.get_mut(&key).unwrap().readonly = readonly;
        Ok(())
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        let mut s = self.state.lock().unwrap();
        let key = Self::lookup_ci(&s, path).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        s.nodes.remove(&key);
        Ok(())
    }

    fn remove_link(&self, path: &Path, reparse: ReparseKind) -> io::Result<()> {
        let mut s = self.state.lock().unwrap();
        let key = Self::lookup_ci(&s, path).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        s.removed_links.push((key.clone(), reparse));
        s.nodes.remove(&key);
        Ok(())
    }

    fn remove_folder(&self, path: &Path) -> io::Result<()> {
        let mut s = self.state.lock().unwrap();
        let key = Self::lookup_ci(&s, path).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        if s.nodes.keys().any(|p| p.parent() == Some(&key)) {
            return Err(io::Error::from(io::ErrorKind::DirectoryNotEmpty));
        }
        s.nodes.remove(&key);
        Ok(())
    }

    fn bin(&self, path: &Path) -> Bin {
        let s = self.state.lock().unwrap();
        let Ok(id) = Self::vol_id_for(&s, path) else { return Bin::No };
        s.bins.get(&id).copied().unwrap_or(Bin::No)
    }

    fn recycle(&self, path: &Path) -> io::Result<()> {
        let mut s = self.state.lock().unwrap();
        let key = Self::lookup_ci(&s, path).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        s.recycled.push(key.clone());
        s.nodes.remove(&key);
        Ok(())
    }
}
