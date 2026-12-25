use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, Utc};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use globset::{Glob, GlobSet, GlobSetBuilder};
use mcugs_protocol::{BackupInfo, BackupPruneResult};
use tar::{Archive, Builder};

use crate::config::{BackupSection, CompressionKind};
use crate::{CoreError, CoreResult};

/// Build a compiled GlobSet from exclude patterns.
fn build_exclude_set(patterns: &[String]) -> CoreResult<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pat in patterns {
        let glob = Glob::new(pat)
            .map_err(|e| CoreError::Config(format!("无效的备份排除模式 '{pat}': {e}")))?;
        builder.add(glob);
    }
    builder
        .build()
        .map_err(|e| CoreError::Config(format!("编译排除规则失败: {e}")))
}

/// Create a backup archive (`.tar.gz` or `.tar.zst`) atomically via a temporary file.
pub fn create_backup_archive(
    workdir: &Path,
    backup_dir: &Path,
    server_name: &str,
    cfg: &BackupSection,
    tag: Option<&str>,
) -> CoreResult<BackupInfo> {
    fs::create_dir_all(backup_dir)?;

    let now = Utc::now();
    let ts = now.format("%Y%m%d-%H%M%S");
    let suffix = match tag.map(str::trim).filter(|s| !s.is_empty()) {
        Some(t) => {
            let safe_tag: String = t
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            format!("-{safe_tag}")
        }
        None => String::new(),
    };

    let ext = cfg.compression.extension();
    let filename = format!("{server_name}-{ts}{suffix}.{ext}");
    let final_path = backup_dir.join(&filename);
    let tmp_path = backup_dir.join(format!(".{filename}.tmp.{}", std::process::id()));

    let excludes = build_exclude_set(&cfg.exclude)?;

    let write_result = match cfg.compression {
        CompressionKind::Gzip => write_tar_gz(workdir, &tmp_path, &cfg.include, &excludes),
        CompressionKind::Zstd => write_tar_zst(workdir, &tmp_path, &cfg.include, &excludes),
    };

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    fs::rename(&tmp_path, &final_path)?;
    let size_bytes = fs::metadata(&final_path)?.len();

    Ok(BackupInfo {
        filename,
        path: final_path.display().to_string(),
        size_bytes,
        created_at: now,
        compression: cfg.compression.as_str().to_string(),
    })
}

fn write_tar_gz(
    workdir: &Path,
    dest: &Path,
    include: &[String],
    excludes: &GlobSet,
) -> CoreResult<()> {
    let file = File::create(dest)?;
    let enc = GzEncoder::new(file, Compression::default());
    let mut tar = Builder::new(enc);
    append_included(&mut tar, workdir, include, excludes)?;
    let enc = tar.into_inner()?;
    enc.finish()?;
    Ok(())
}

fn write_tar_zst(
    workdir: &Path,
    dest: &Path,
    include: &[String],
    excludes: &GlobSet,
) -> CoreResult<()> {
    let file = File::create(dest)?;
    let enc = zstd::stream::write::Encoder::new(file, 3)?;
    let mut tar = Builder::new(enc);
    append_included(&mut tar, workdir, include, excludes)?;
    let enc = tar.into_inner()?;
    enc.finish()?;
    Ok(())
}

fn append_included<W: io::Write>(
    tar: &mut Builder<W>,
    workdir: &Path,
    include: &[String],
    excludes: &GlobSet,
) -> CoreResult<()> {
    let mut added_any = false;
    for rel in include {
        let rel_path = Path::new(rel);
        let full_path = workdir.join(rel_path);
        if !full_path.exists() {
            continue;
        }
        append_path_recursive(tar, workdir, &full_path, excludes, &mut added_any)?;
    }
    if !added_any {
        return Err(CoreError::Other(
            "备份包含列表中的所有路径均不存在，无法创建空归档".to_string(),
        ));
    }
    Ok(())
}

fn append_path_recursive<W: io::Write>(
    tar: &mut Builder<W>,
    workdir: &Path,
    current: &Path,
    excludes: &GlobSet,
    added_any: &mut bool,
) -> CoreResult<()> {
    let rel = current.strip_prefix(workdir).unwrap_or(current);

    if excludes.is_match(rel)
        || rel
            .file_name()
            .is_some_and(|name| excludes.is_match(Path::new(name)))
    {
        return Ok(());
    }

    let meta = fs::symlink_metadata(current)?;
    if meta.is_dir() {
        tar.append_dir(rel, current)?;
        *added_any = true;
        for entry in fs::read_dir(current)? {
            let entry = entry?;
            append_path_recursive(tar, workdir, &entry.path(), excludes, added_any)?;
        }
    } else if meta.is_file() {
        tar.append_path_with_name(current, rel)?;
        *added_any = true;
    }
    Ok(())
}

/// List all backups for a server, sorted newest-first.
pub fn list_backups(backup_dir: &Path) -> CoreResult<Vec<BackupInfo>> {
    if !backup_dir.exists() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    for entry in fs::read_dir(backup_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let compression = if name.ends_with(".tar.gz") {
            "gzip"
        } else if name.ends_with(".tar.zst") {
            "zstd"
        } else {
            continue;
        };
        let meta = entry.metadata()?;
        let created_at: DateTime<Utc> = meta
            .modified()
            .map(DateTime::<Utc>::from)
            .unwrap_or_else(|_| Utc::now());

        items.push(BackupInfo {
            filename: name.to_string(),
            path: path.display().to_string(),
            size_bytes: meta.len(),
            created_at,
            compression: compression.to_string(),
        });
    }

    items.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.filename.cmp(&a.filename))
    });
    Ok(items)
}

/// Delete oldest backups beyond `keep_last`.
pub fn prune_backups(backup_dir: &Path, keep_last: usize) -> CoreResult<BackupPruneResult> {
    let backups = list_backups(backup_dir)?;
    if backups.len() <= keep_last {
        return Ok(BackupPruneResult {
            deleted: Vec::new(),
            kept: backups.len(),
        });
    }

    let mut deleted = Vec::new();
    for old in backups.iter().skip(keep_last) {
        let p = Path::new(&old.path);
        if p.exists() {
            fs::remove_file(p)?;
            deleted.push(old.filename.clone());
        }
    }

    Ok(BackupPruneResult {
        deleted,
        kept: keep_last,
    })
}

/// Restore a backup archive into `workdir`.
/// Caller MUST ensure the server is stopped before invoking this function.
/// Always creates a pre-restore safety snapshot first!
pub fn restore_backup(
    workdir: &Path,
    backup_dir: &Path,
    server_name: &str,
    cfg: &BackupSection,
    archive_name: &str,
) -> CoreResult<BackupInfo> {
    let archive_path = resolve_backup_path(backup_dir, archive_name)?;
    if !archive_path.is_file() {
        return Err(CoreError::Config(format!(
            "备份归档不存在: {}",
            archive_path.display()
        )));
    }

    // Create a pre-restore safety snapshot before modifying workdir.
    let safety_snapshot =
        create_backup_archive(workdir, backup_dir, server_name, cfg, Some("pre-restore"))?;

    let fname = archive_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();

    if fname.ends_with(".tar.gz") {
        let file = File::open(&archive_path)?;
        let dec = GzDecoder::new(file);
        safe_unpack_archive(Archive::new(dec), workdir)?;
    } else if fname.ends_with(".tar.zst") {
        let file = File::open(&archive_path)?;
        let dec = zstd::stream::read::Decoder::new(file)?;
        safe_unpack_archive(Archive::new(dec), workdir)?;
    } else {
        return Err(CoreError::Config(format!("不支持的备份归档格式: {fname}")));
    }

    Ok(safety_snapshot)
}

fn resolve_backup_path(backup_dir: &Path, archive_name: &str) -> CoreResult<PathBuf> {
    let p = Path::new(archive_name);
    if p.is_absolute() {
        return Ok(p.to_path_buf());
    }
    if archive_name.contains("..") {
        return Err(CoreError::Config("备份文件名不能包含 '..'".to_string()));
    }
    Ok(backup_dir.join(archive_name))
}

fn safe_unpack_archive<R: io::Read>(mut archive: Archive<R>, dest: &Path) -> CoreResult<()> {
    fs::create_dir_all(dest)?;
    for entry_res in archive.entries()? {
        let mut entry = entry_res?;
        let rel = entry.path()?.into_owned();
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::RootDir))
        {
            return Err(CoreError::Config(format!(
                "检测到不安全的归档路径: {}",
                rel.display()
            )));
        }
        let target = dest.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        entry.unpack(&target)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_backup_create_list_prune_and_restore_gzip_and_zstd() {
        let tmp = TempDir::new().unwrap();
        let workdir = tmp.path().join("server");
        let backup_dir = tmp.path().join("backups");
        fs::create_dir_all(workdir.join("world")).unwrap();
        fs::create_dir_all(workdir.join("cache")).unwrap();

        fs::write(workdir.join("world/level.dat"), b"original-world-data").unwrap();
        fs::write(workdir.join("world/session.lock"), b"lock").unwrap();
        fs::write(workdir.join("cache/tmp.bin"), b"ignored").unwrap();
        fs::write(workdir.join("server.properties"), "motd=Hello\n").unwrap();

        let cfg = BackupSection {
            enabled: true,
            cron: String::new(),
            keep_last: 1,
            compression: CompressionKind::Gzip,
            include: vec!["world".into(), "server.properties".into()],
            exclude: vec!["*.lock".into(), "cache/**".into()],
            flush_timeout_secs: 5,
        };

        let b1 = create_backup_archive(&workdir, &backup_dir, "srv", &cfg, Some("v1")).unwrap();
        assert!(Path::new(&b1.path).exists());
        assert_eq!(b1.compression, "gzip");

        // Mutate world and create a zstd backup
        fs::write(workdir.join("world/level.dat"), b"mutated-world-data").unwrap();
        let mut zcfg = cfg.clone();
        zcfg.compression = CompressionKind::Zstd;
        let b2 = create_backup_archive(&workdir, &backup_dir, "srv", &zcfg, Some("v2")).unwrap();
        assert_eq!(b2.compression, "zstd");

        let list = list_backups(&backup_dir).unwrap();
        assert_eq!(list.len(), 2);

        // Restore v1 (should create a pre-restore snapshot and recover original-world-data)
        let snapshot = restore_backup(&workdir, &backup_dir, "srv", &cfg, &b1.filename).unwrap();
        assert!(snapshot.filename.contains("pre-restore"));
        assert_eq!(
            fs::read(workdir.join("world/level.dat")).unwrap(),
            b"original-world-data"
        );

        // Prune keeping only 1
        let pruned = prune_backups(&backup_dir, 1).unwrap();
        assert_eq!(pruned.kept, 1);
        assert_eq!(pruned.deleted.len(), 2);
        assert_eq!(list_backups(&backup_dir).unwrap().len(), 1);
    }
}
