//! File names and contents never leave this process. A change to the index,
//! an untracked file or HEAD must invalidate a previously prepared packet.
use super::{Binding, Result, error, git, revision};
use crate::sha256::hex;
use serde::Serialize;
use std::io::Read;
use std::path::Component;

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Checkout {
    pub revision: String,
    pub branch: String,
    pub dirty: bool,
    pub fingerprint: String,
}

const LIMIT: u64 = 8 * 1024 * 1024;
const MAX_FILES: usize = 512;

impl Binding {
    pub(crate) fn checkpoint(&self) -> Result<Checkout> {
        let root = &self.root;
        let unavailable = || error("Cannot identify the checkout. Verify its binding and retry.");
        if root.canonicalize().map_err(|_| unavailable())? != *root
            || !git(root, &["rev-parse", "--show-prefix"])?
                .iter()
                .all(u8::is_ascii_whitespace)
        {
            return Err(unavailable());
        }
        let head = revision(root)?;
        let branch = || -> Result<String> {
            let raw = git(root, &["rev-parse", "--abbrev-ref", "HEAD"])?;
            let name = std::str::from_utf8(&raw).map_err(|_| unavailable())?.trim();
            if name.is_empty() || name.len() > 512 || name.chars().any(char::is_control) {
                return Err(unavailable());
            }
            Ok(name.to_owned())
        };
        let name = branch()?;
        let status = || {
            git(
                root,
                &[
                    "status",
                    "-z",
                    "--porcelain=v1",
                    "--untracked-files=all",
                    "--no-renames",
                    "--ignore-submodules=none",
                ],
            )
        };
        let paths = status()?;
        let index = || {
            git(
                root,
                &[
                    "diff",
                    "--cached",
                    "--raw",
                    "--no-abbrev",
                    "--no-renames",
                    "--no-ext-diff",
                    "--no-textconv",
                    "-z",
                    "HEAD",
                ],
            )
        };
        let staged = index()?;
        let mut data = vec![
            hex(root.as_os_str().as_encoded_bytes()),
            hex(&paths),
            hex(&staged),
        ];
        let mut left = LIMIT;
        let large = || {
            error(
                "More than 512 changes or 8 MiB of modified files. Narrow the checkout before preparing a packet.",
            )
        };
        for (i, record) in paths
            .split(|&v| v == 0)
            .filter(|v| !v.is_empty())
            .enumerate()
        {
            if i >= MAX_FILES {
                return Err(large());
            }
            if record.len() < 4 || record[2] != b' ' {
                return Err(unavailable());
            }
            let raw = std::str::from_utf8(&record[3..]).map_err(|_| unavailable())?;
            let relative = std::path::Path::new(raw);
            let mut path = root.to_path_buf();
            let removed = record[1] == b'D' || record.starts_with(b"D ");
            for part in relative.components() {
                if !matches!(part, Component::Normal(_)) {
                    return Err(unavailable());
                }
                path.push(part);
                if path.try_exists().map_err(|_| unavailable())?
                    && path
                        .symlink_metadata()
                        .map_err(|_| unavailable())?
                        .file_type()
                        .is_symlink()
                {
                    return Err(unavailable());
                }
            }
            if removed && !path.try_exists().map_err(|_| unavailable())? {
                data.push("deleted".into());
                continue;
            }
            if !path
                .canonicalize()
                .map_err(|_| unavailable())?
                .starts_with(root)
            {
                return Err(unavailable());
            }
            let meta = path.metadata().map_err(|_| unavailable())?;
            if !meta.is_file() {
                return Err(unavailable());
            }
            if meta.len() > left {
                return Err(large());
            }
            let mut buf = Vec::new();
            std::fs::File::open(&path)
                .map_err(|_| unavailable())?
                .take(left + 1)
                .read_to_end(&mut buf)
                .map_err(|_| unavailable())?;
            let after = path.metadata().map_err(|_| unavailable())?;
            if meta.len() != buf.len() as u64
                || after.len() != meta.len()
                || meta.modified().ok() != after.modified().ok()
            {
                return Err(unavailable());
            }
            data.push(hex(&buf));
            left -= meta.len();
        }
        if name != branch()? || head != revision(root)? || paths != status()? || staged != index()?
        {
            return Err(error("Checkout changed while capturing. Retry."));
        }
        Ok(Checkout {
            revision: head,
            branch: name,
            dirty: !paths.is_empty(),
            fingerprint: hex(data.join("|").as_bytes()),
        })
    }
}
