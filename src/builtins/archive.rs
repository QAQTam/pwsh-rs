use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::i18n;
use crate::value::{FsEntry, Value};

use super::{
    BuiltinContext, BuiltinKind, BuiltinResult, EvalArg, eol, is_param, normalize_pipeline_input,
    resolve_path, strip_verbatim_prefix, wildcard_match,
};

pub fn preflight(kind: BuiltinKind, raw_args: &[Option<String>]) -> Result<(), String> {
    match kind {
        BuiltinKind::CompressArchive => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-force", "-update", "-passthru"]) {
                            i += 1;
                            continue;
                        }
                        if is_param(
                            a,
                            &[
                                "-path",
                                "-literalpath",
                                "-destinationpath",
                                "-compressionlevel",
                            ],
                        ) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Compress-Archive parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::ExpandArchive => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-force", "-passthru"]) {
                            i += 1;
                            continue;
                        }
                        if is_param(a, &["-path", "-literalpath", "-destinationpath"]) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Expand-Archive parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        _ => unreachable!(),
    }
}

pub fn run(
    kind: BuiltinKind,
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    match kind {
        BuiltinKind::CompressArchive => run_compress_archive(args, ctx),
        BuiltinKind::ExpandArchive => run_expand_archive(args, ctx),
        _ => unreachable!(),
    }
}

fn run_compress_archive(
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    let mut paths: Vec<(String, bool)> = Vec::new(); // (raw_path, is_literal)
    let mut dest_raw: Option<String> = None;
    let mut compression = "optimal".to_string();
    let mut force = false;
    let mut update = false;
    let mut pass_thru = false;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-force"]) {
                force = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-update"]) {
                update = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-passthru"]) {
                pass_thru = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-path"]) && i + 1 < args.len() {
                if let Some(list) = args[i + 1].as_str_list() {
                    for p in list {
                        paths.push((p, false));
                    }
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-literalpath"]) && i + 1 < args.len() {
                if let Some(list) = args[i + 1].as_str_list() {
                    for p in list {
                        paths.push((p, true));
                    }
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-destinationpath"]) && i + 1 < args.len() {
                dest_raw = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-compressionlevel"]) && i + 1 < args.len() {
                if let Some(c) = args[i + 1].as_str() {
                    compression = c.to_ascii_lowercase();
                }
                i += 2;
                continue;
            }
            if s.starts_with('-') {
                return Err(format!("Compress-Archive parameter '{}'", s));
            }
        }

        // Positional args: 1st = Path, 2nd = DestinationPath
        if paths.is_empty() {
            if let Some(list) = args[i].as_str_list() {
                for p in list {
                    paths.push((p, false));
                }
            }
        } else if dest_raw.is_none() {
            dest_raw = args[i].as_str();
        }
        i += 1;
    }

    // Pipeline input fallback for paths
    if paths.is_empty() {
        for item in normalize_pipeline_input(ctx.input) {
            match item {
                Value::FsEntry(e) => {
                    paths.push((e.path.to_string_lossy().into_owned(), true));
                }
                Value::PathInfo(p) => {
                    paths.push((p, true));
                }
                other => {
                    let s = other.to_ps_string();
                    if !s.is_empty() {
                        paths.push((s, false));
                    }
                }
            }
        }
    }

    if paths.is_empty() {
        return Ok(BuiltinResult::error(format!(
            "Compress-Archive: missing required parameter -Path{}",
            eol()
        )));
    }
    let Some(mut dest_str) = dest_raw else {
        return Ok(BuiltinResult::error(format!(
            "Compress-Archive: missing required parameter -DestinationPath{}",
            eol()
        )));
    };

    // PowerShell appends `.zip` automatically if DestinationPath does not end with `.zip`
    if !dest_str.to_ascii_lowercase().ends_with(".zip") {
        dest_str.push_str(".zip");
    }
    let dest_path = resolve_path(ctx.cwd, &dest_str);

    let file_opts = match compression.as_str() {
        "optimal" => SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(6)),
        "fastest" => SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(1)),
        "nocompression" => SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored),
        other => {
            return Ok(BuiltinResult::error(format!(
                "Compress-Archive: invalid -CompressionLevel '{}' (expected Optimal, Fastest, NoCompression){}",
                other,
                eol()
            )));
        }
    };

    if dest_path.exists() && !force && !update {
        return Ok(BuiltinResult::error(format!(
            "{}{}",
            i18n::err_item_exists("Compress-Archive", &dest_path),
            eol()
        )));
    }

    // Expand source paths and collect (zip_entry_name, disk_path, is_dir)
    let mut entries_to_add: Vec<(String, PathBuf, bool)> = Vec::new();
    for (raw, is_literal) in &paths {
        let matched = expand_input_path(ctx.cwd, raw, *is_literal);
        if matched.is_empty() {
            let p = resolve_path(ctx.cwd, raw);
            return Ok(BuiltinResult::error(format!(
                "{}{}",
                i18n::err_path_not_found("Compress-Archive", &p),
                eol()
            )));
        }
        for item_path in matched {
            if let Err(e) = collect_archive_entries(&item_path, &mut entries_to_add) {
                return Ok(BuiltinResult::error(format!(
                    "Compress-Archive: {}{}",
                    e,
                    eol()
                )));
            }
        }
    }

    // Ensure parent directory exists
    if let Some(parent) = dest_path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            if let Err(e) = fs::create_dir_all(parent) {
                return Ok(BuiltinResult::error(format!(
                    "Compress-Archive: failed to create parent directory '{}': {}{}",
                    parent.display(),
                    e,
                    eol()
                )));
            }
        }
    }

    // Build set of new entry names (case-insensitive on Windows) for -Update deduplication
    let new_names: HashSet<String> = entries_to_add
        .iter()
        .map(|(n, _, _)| n.to_ascii_lowercase())
        .collect();

    // If -Update and archive already exists, write to a temporary file first and copy unchanged entries
    let existing_update = update && dest_path.exists();
    let write_target = if existing_update {
        dest_path.with_extension("zip.pwsh_rs_tmp")
    } else {
        dest_path.clone()
    };

    let write_res = (|| -> Result<(), String> {
        let out_file = File::create(&write_target)
            .map_err(|e| format!("failed to create '{}': {}", write_target.display(), e))?;
        let mut writer = ZipWriter::new(out_file);

        if existing_update {
            let old_file = File::open(&dest_path)
                .map_err(|e| format!("failed to open existing archive '{}': {}", dest_path.display(), e))?;
            let mut old_zip = ZipArchive::new(old_file)
                .map_err(|e| format!("failed to read existing archive '{}': {}", dest_path.display(), e))?;
            for idx in 0..old_zip.len() {
                let mut old_entry = old_zip
                    .by_index(idx)
                    .map_err(|e| format!("failed reading entry #{}: {}", idx, e))?;
                let name = old_entry
                    .name()
                    .map_err(|e| format!("invalid entry name at #{}: {}", idx, e))?
                    .into_owned();
                let key = name.trim_end_matches('/').to_ascii_lowercase();
                if new_names.contains(&key) || new_names.contains(&name.to_ascii_lowercase()) {
                    continue;
                }
                if old_entry.is_dir() {
                    writer
                        .add_directory(&name, file_opts)
                        .map_err(|e| e.to_string())?;
                } else {
                    writer
                        .start_file(&name, file_opts)
                        .map_err(|e| e.to_string())?;
                    std::io::copy(&mut old_entry, &mut writer).map_err(|e| e.to_string())?;
                }
            }
        }

        let mut seen = HashSet::new();
        let mut buf = [0u8; 64 * 1024];
        for (zip_name, disk_path, is_dir) in &entries_to_add {
            let dedup_key = zip_name.to_ascii_lowercase();
            if !seen.insert(dedup_key) {
                continue;
            }
            if *is_dir {
                let dir_name = if zip_name.ends_with('/') {
                    zip_name.clone()
                } else {
                    format!("{}/", zip_name)
                };
                writer
                    .add_directory(&dir_name, file_opts)
                    .map_err(|e| format!("failed adding directory '{}': {}", dir_name, e))?;
            } else {
                writer
                    .start_file(zip_name, file_opts)
                    .map_err(|e| format!("failed adding file '{}': {}", zip_name, e))?;
                let mut f = File::open(disk_path)
                    .map_err(|e| format!("failed opening '{}': {}", disk_path.display(), e))?;
                loop {
                    let n = f
                        .read(&mut buf)
                        .map_err(|e| format!("failed reading '{}': {}", disk_path.display(), e))?;
                    if n == 0 {
                        break;
                    }
                    writer
                        .write_all(&buf[..n])
                        .map_err(|e| format!("failed writing '{}': {}", zip_name, e))?;
                }
            }
        }

        writer.finish().map_err(|e| format!("failed finalizing zip: {}", e))?;
        Ok(())
    })();

    if let Err(e) = write_res {
        if existing_update {
            let _ = fs::remove_file(&write_target);
        }
        return Ok(BuiltinResult::error(format!(
            "Compress-Archive: {}{}",
            e,
            eol()
        )));
    }

    if existing_update {
        if let Err(e) = fs::rename(&write_target, &dest_path) {
            // On Windows rename over existing can fail; remove and retry
            let _ = fs::remove_file(&dest_path);
            if let Err(e2) = fs::rename(&write_target, &dest_path) {
                let _ = fs::remove_file(&write_target);
                return Ok(BuiltinResult::error(format!(
                    "Compress-Archive: failed updating '{}': {} / {}{}",
                    dest_path.display(),
                    e,
                    e2,
                    eol()
                )));
            }
        }
    }

    if pass_thru {
        if let Some(entry) = make_fs_entry(&dest_path) {
            return Ok(BuiltinResult::values(vec![Value::FsEntry(entry)]));
        }
    }
    Ok(BuiltinResult::empty(true))
}

fn run_expand_archive(
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    let mut src_raw: Option<(String, bool)> = None;
    let mut dest_raw: Option<String> = None;
    let mut force = false;
    let mut pass_thru = false;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-force"]) {
                force = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-passthru"]) {
                pass_thru = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-path"]) && i + 1 < args.len() {
                if let Some(p) = args[i + 1].as_str() {
                    src_raw = Some((p, false));
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-literalpath"]) && i + 1 < args.len() {
                if let Some(p) = args[i + 1].as_str() {
                    src_raw = Some((p, true));
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-destinationpath"]) && i + 1 < args.len() {
                dest_raw = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if s.starts_with('-') {
                return Err(format!("Expand-Archive parameter '{}'", s));
            }
            if src_raw.is_none() {
                src_raw = Some((s, false));
                i += 1;
                continue;
            }
            if dest_raw.is_none() {
                dest_raw = Some(s);
                i += 1;
                continue;
            }
        }
        i += 1;
    }

    let Some((raw_src, is_literal)) = src_raw else {
        return Ok(BuiltinResult::error(format!(
            "Expand-Archive: missing required parameter -Path{}",
            eol()
        )));
    };

    let matched = expand_input_path(ctx.cwd, &raw_src, is_literal);
    let src_path = match matched.into_iter().next() {
        Some(p) => p,
        None => {
            let p = resolve_path(ctx.cwd, &raw_src);
            return Ok(BuiltinResult::error(format!(
                "{}{}",
                i18n::err_path_not_found("Expand-Archive", &p),
                eol()
            )));
        }
    };

    let dest_dir = match dest_raw {
        Some(d) => resolve_path(ctx.cwd, &d),
        None => {
            let stem = src_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "extracted".to_string());
            ctx.cwd.join(stem)
        }
    };

    if let Err(e) = fs::create_dir_all(&dest_dir) {
        return Ok(BuiltinResult::error(format!(
            "Expand-Archive: failed creating destination '{}': {}{}",
            dest_dir.display(),
            e,
            eol()
        )));
    }

    let file = match File::open(&src_path) {
        Ok(f) => f,
        Err(e) => {
            return Ok(BuiltinResult::error(format!(
                "{}{}",
                i18n::err_cannot_read_file("Expand-Archive", &src_path, &e),
                eol()
            )));
        }
    };

    let mut archive = match ZipArchive::new(file) {
        Ok(a) => a,
        Err(e) => {
            return Ok(BuiltinResult::error(format!(
                "Expand-Archive: '{}' is not a valid ZIP archive: {}{}",
                src_path.display(),
                e,
                eol()
            )));
        }
    };

    let mut extracted_entries: Vec<Value> = Vec::new();
    for idx in 0..archive.len() {
        let mut entry = match archive.by_index(idx) {
            Ok(e) => e,
            Err(e) => {
                return Ok(BuiltinResult::error(format!(
                    "Expand-Archive: failed reading zip entry #{}: {}{}",
                    idx,
                    e,
                    eol()
                )));
            }
        };

        let display_name = entry
            .name()
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| String::from_utf8_lossy(entry.name_raw()).into_owned());

        // Zip-Slip path traversal protection
        let Some(rel_path) = entry.enclosed_name() else {
            return Ok(BuiltinResult::error(format!(
                "Expand-Archive: blocked unsafe archive entry '{}' (path traversal detected){}",
                display_name,
                eol()
            )));
        };
        if !is_safe_relative_path(&rel_path) {
            return Ok(BuiltinResult::error(format!(
                "Expand-Archive: blocked unsafe archive entry '{}' (path traversal detected){}",
                display_name,
                eol()
            )));
        }

        let out_path = dest_dir.join(&rel_path);
        if entry.is_dir() {
            if let Err(e) = fs::create_dir_all(&out_path) {
                return Ok(BuiltinResult::error(format!(
                    "Expand-Archive: failed creating directory '{}': {}{}",
                    out_path.display(),
                    e,
                    eol()
                )));
            }
            if pass_thru {
                if let Some(fe) = make_fs_entry(&out_path) {
                    extracted_entries.push(Value::FsEntry(fe));
                }
            }
        } else {
            if out_path.exists() && !force {
                return Ok(BuiltinResult::error(format!(
                    "{}{}",
                    i18n::err_item_exists("Expand-Archive", &out_path),
                    eol()
                )));
            }
            if let Some(parent) = out_path.parent() {
                if !parent.exists() {
                    if let Err(e) = fs::create_dir_all(parent) {
                        return Ok(BuiltinResult::error(format!(
                            "Expand-Archive: failed creating directory '{}': {}{}",
                            parent.display(),
                            e,
                            eol()
                        )));
                    }
                }
            }
            let mut out_file = match File::create(&out_path) {
                Ok(f) => f,
                Err(e) => {
                    return Ok(BuiltinResult::error(format!(
                        "Expand-Archive: failed creating '{}': {}{}",
                        out_path.display(),
                        e,
                        eol()
                    )));
                }
            };
            if let Err(e) = std::io::copy(&mut entry, &mut out_file) {
                return Ok(BuiltinResult::error(format!(
                    "Expand-Archive: failed extracting '{}': {}{}",
                    out_path.display(),
                    e,
                    eol()
                )));
            }
            if pass_thru {
                if let Some(fe) = make_fs_entry(&out_path) {
                    extracted_entries.push(Value::FsEntry(fe));
                }
            }
        }
    }

    if pass_thru {
        Ok(BuiltinResult::values(extracted_entries))
    } else {
        Ok(BuiltinResult::empty(true))
    }
}

fn is_safe_relative_path(rel: &Path) -> bool {
    if rel.is_absolute() {
        return false;
    }
    for comp in rel.components() {
        match comp {
            Component::Normal(_) => {}
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    true
}

fn expand_input_path(cwd: &Path, raw: &str, is_literal: bool) -> Vec<PathBuf> {
    if is_literal || (!raw.contains('*') && !raw.contains('?')) {
        let p = resolve_path(cwd, raw);
        return if p.exists() { vec![p] } else { Vec::new() };
    }

    let resolved = resolve_path(cwd, raw);
    let Some(file_pat) = resolved.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return Vec::new();
    };
    let parent = resolved
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(cwd);

    let Ok(rd) = fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if wildcard_match(&file_pat, &name) {
            out.push(entry.path());
        }
    }
    out.sort();
    out
}

fn collect_archive_entries(
    root_item: &Path,
    out: &mut Vec<(String, PathBuf, bool)>,
) -> Result<(), String> {
    let meta = fs::metadata(root_item)
        .map_err(|e| format!("failed reading metadata for '{}': {}", root_item.display(), e))?;
    let root_name = root_item
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| format!("invalid path '{}'", root_item.display()))?;

    if meta.is_file() {
        out.push((root_name, root_item.to_path_buf(), false));
        return Ok(());
    }
    if meta.is_dir() {
        walk_dir_for_zip(root_item, &root_name, out)?;
    }
    Ok(())
}

fn walk_dir_for_zip(
    dir: &Path,
    prefix: &str,
    out: &mut Vec<(String, PathBuf, bool)>,
) -> Result<(), String> {
    let mut children: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("failed reading directory '{}': {}", dir.display(), e))?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .collect();
    children.sort();

    if children.is_empty() {
        out.push((format!("{}/", prefix), dir.to_path_buf(), true));
        return Ok(());
    }

    for child in children {
        let name = child
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let zip_path = format!("{}/{}", prefix, name);
        let meta = fs::metadata(&child)
            .map_err(|e| format!("failed reading metadata for '{}': {}", child.display(), e))?;
        if meta.is_dir() {
            walk_dir_for_zip(&child, &zip_path, out)?;
        } else if meta.is_file() {
            out.push((zip_path, child, false));
        }
    }
    Ok(())
}

fn make_fs_entry(path: &Path) -> Option<FsEntry> {
    let meta = fs::metadata(path).ok()?;
    let clean = strip_verbatim_prefix(&fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()));
    let parent = clean
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_default();
    let file_name = clean
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Some(FsEntry {
        path: clean,
        parent,
        rel_name: file_name.clone(),
        file_name,
        is_dir: meta.is_dir(),
        len: if meta.is_dir() { 0 } else { meta.len() },
        mtime: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
    })
}
