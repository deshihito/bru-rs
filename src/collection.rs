//! Collection loading and traversal.
//!
//! Source: ref-bruno/packages/bruno-cli/src/utils/collection.js
//! (createCollectionJsonFromPathname / getCallStack /
//! getAllRequestsInFolder) and ref-bruno/packages/bruno-common/src/
//! collection/index.ts (sortByNameThenSequence).

use crate::bru::{parse_bru, request_item_from_parsed, root_from_parsed, RequestItem, RootData};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct Folder {
    pub name: String, // directory name
    pub pathname: PathBuf,
    pub seq: Option<i64>,
    pub root: Option<RootData>,
    /// folders first (sorted), then requests (seq order) — mirrors the
    /// original items array (folders.concat(requests))
    pub items: Vec<FolderItem>,
}

#[derive(Debug)]
pub enum FolderItem {
    Folder(Folder),
    Request(RequestItem),
}

#[derive(Debug)]
pub struct Collection {
    pub root_path: PathBuf,
    pub name: String,
    /// Raw parsed bruno.json (proxy / clientCertificates / http.version
    /// are read from here by the transport layer).
    pub bruno_config: serde_json::Value,
    pub root: Option<RootData>,
    pub items: Vec<FolderItem>,
    pub skipped_files: Vec<(PathBuf, String)>,
}

pub enum LoadError {
    NotInCollection,
    Io(String),
}

/// sortByNameThenSequence: alphabetical by name; folders with a valid
/// (positive integer) seq are inserted at position seq-1.
fn sort_folders(folders: &mut Vec<Folder>) {
    folders.sort_by(|a, b| a.name.cmp(&b.name));
    let old = std::mem::take(folders);
    let mut base: Vec<Folder> = Vec::new();
    let mut with_seq: Vec<Folder> = Vec::new();
    for f in old {
        if f.seq.map(|s| s > 0).unwrap_or(false) {
            with_seq.push(f);
        } else {
            base.push(f);
        }
    }
    for f in with_seq {
        let pos = ((f.seq.unwrap() - 1) as usize).min(base.len());
        base.insert(pos, f);
    }
    *folders = base;
}

fn traverse(dir: &Path, skipped: &mut Vec<(PathBuf, String)>, is_root: bool) -> Vec<FolderItem> {
    let mut folders: Vec<Folder> = Vec::new();
    let mut requests: Vec<RequestItem> = Vec::new();

    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return Vec::new(),
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();

    for path in paths {
        let fname = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        let meta = match std::fs::metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.is_dir() {
            if fname == ".git" || fname == "node_modules" {
                continue;
            }
            if is_root && fname == "environments" {
                continue;
            }
            if path.to_string_lossy().contains("node_modules") {
                continue;
            }
            let mut folder = Folder {
                name: fname,
                pathname: path.clone(),
                seq: None,
                root: None,
                items: Vec::new(),
            };
            let folder_bru = path.join("folder.bru");
            if folder_bru.exists() {
                if let Ok(content) = std::fs::read_to_string(&folder_bru) {
                    if let Ok(parsed) = parse_bru(&content) {
                        let root = root_from_parsed(&parsed);
                        folder.seq = root.seq;
                        folder.root = Some(root);
                    }
                }
            }
            folder.items = traverse(&path, skipped, false);
            folders.push(folder);
        } else if path.extension().map(|e| e == "bru").unwrap_or(false) {
            if fname == "collection.bru" || fname == "folder.bru" {
                continue;
            }
            match std::fs::read_to_string(&path) {
                Ok(content) => match parse_bru(&content) {
                    Ok(parsed) => {
                        let mut item = request_item_from_parsed(&parsed, path.clone());
                        if item.name.is_empty() {
                            item.name = path
                                .file_stem()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .to_string();
                        }
                        requests.push(item);
                    }
                    Err(e) => {
                        eprintln!("Warning: Skipping invalid file {}\nError: {}", path.display(), e);
                        skipped.push((path.clone(), e));
                    }
                },
                Err(e) => {
                    eprintln!("Warning: Skipping invalid file {}\nError: {}", path.display(), e);
                    skipped.push((path.clone(), e.to_string()));
                }
            }
        }
    }

    sort_folders(&mut folders);
    requests.sort_by_key(|r| r.seq); // stable sort, mirrors JS sort by seq

    let mut items: Vec<FolderItem> = Vec::new();
    for f in folders {
        items.push(FolderItem::Folder(f));
    }
    for r in requests {
        items.push(FolderItem::Request(r));
    }
    items
}

pub fn load_collection(root: &Path) -> Result<Collection, LoadError> {
    let bruno_json = root.join("bruno.json");
    if !bruno_json.exists() {
        return Err(LoadError::NotInCollection);
    }
    let config_text = std::fs::read_to_string(&bruno_json).map_err(|e| LoadError::Io(e.to_string()))?;
    let config: serde_json::Value =
        serde_json::from_str(&config_text).map_err(|e| LoadError::Io(e.to_string()))?;
    let name = config
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let root_data = {
        let collection_bru = root.join("collection.bru");
        if collection_bru.exists() {
            std::fs::read_to_string(&collection_bru)
                .ok()
                .and_then(|c| parse_bru(&c).ok())
                .map(|p| root_from_parsed(&p))
        } else {
            None
        }
    };

    let mut skipped = Vec::new();
    let items = traverse(root, &mut skipped, true);
    Ok(Collection {
        root_path: root.to_path_buf(),
        name,
        bruno_config: config,
        root: root_data,
        items,
        skipped_files: skipped,
    })
}

/// getAllRequestsInFolder: iterate items in order; folders contribute
/// only when recursive.
fn collect_from_items<'a>(items: &'a [FolderItem], recursive: bool, out: &mut Vec<&'a RequestItem>) {
    for item in items {
        match item {
            FolderItem::Request(r) => out.push(r),
            FolderItem::Folder(f) => {
                if recursive {
                    collect_from_items(&f.items, recursive, out);
                }
            }
        }
    }
}

fn find_folder<'a>(items: &'a [FolderItem], path: &Path) -> Option<&'a Folder> {
    for item in items {
        if let FolderItem::Folder(f) = item {
            if f.pathname == path {
                return Some(f);
            }
            if let Some(found) = find_folder(&f.items, path) {
                return Some(found);
            }
        }
    }
    None
}

fn find_request<'a>(items: &'a [FolderItem], path: &Path) -> Option<&'a RequestItem> {
    for item in items {
        match item {
            FolderItem::Request(r) => {
                if r.pathname == path {
                    return Some(r);
                }
            }
            FolderItem::Folder(f) => {
                if let Some(found) = find_request(&f.items, path) {
                    return Some(found);
                }
            }
        }
    }
    None
}

/// Ancestor folder roots (collection root first, innermost folder last)
/// plus the collection root data, for inheritance merging.
pub fn tree_path<'a>(
    collection: &'a Collection,
    target: &Path,
) -> Vec<Option<&'a RootData>> {
    fn walk<'a>(
        items: &'a [FolderItem],
        target: &Path,
        trail: &mut Vec<Option<&'a RootData>>,
    ) -> bool {
        for item in items {
            match item {
                FolderItem::Request(r) => {
                    if r.pathname == target {
                        return true;
                    }
                }
                FolderItem::Folder(f) => {
                    trail.push(f.root.as_ref());
                    if walk(&f.items, target, trail) {
                        return true;
                    }
                    trail.pop();
                }
            }
        }
        false
    }
    let mut trail = vec![collection.root.as_ref()];
    if walk(&collection.items, target, &mut trail) {
        trail
    } else {
        vec![collection.root.as_ref()]
    }
}

/// Resolve CLI path arguments into the ordered request list (getCallStack).
pub fn get_call_stack<'a>(
    collection: &'a Collection,
    resolved_paths: &[PathBuf],
    recursive: bool,
) -> Vec<&'a RequestItem> {
    let mut out: Vec<&RequestItem> = Vec::new();
    for p in resolved_paths {
        if *p == collection.root_path {
            collect_from_items(&collection.items, recursive, &mut out);
            continue;
        }
        if p.is_dir() {
            if let Some(folder) = find_folder(&collection.items, p) {
                collect_from_items(&folder.items, recursive, &mut out);
            }
            continue;
        }
        if let Some(req) = find_request(&collection.items, p) {
            out.push(req);
        }
    }
    out
}

/// Effective tags of a request: own tags plus ancestor folders' tags.
pub fn effective_tags(collection: &Collection, item: &RequestItem) -> Vec<String> {
    let mut tags = item.tags.clone();
    fn walk(items: &[FolderItem], target: &Path, acc: &mut Vec<String>) -> bool {
        for it in items {
            match it {
                FolderItem::Request(r) => {
                    if r.pathname == target {
                        return true;
                    }
                }
                FolderItem::Folder(f) => {
                    let before = acc.len();
                    if let Some(root) = &f.root {
                        acc.extend(root.tags.iter().cloned());
                    }
                    if walk(&f.items, target, acc) {
                        return true;
                    }
                    acc.truncate(before);
                }
            }
        }
        false
    }
    let mut inherited = Vec::new();
    walk(&collection.items, &item.pathname, &mut inherited);
    tags.extend(inherited);
    tags
}
