use std::fs::{self, OpenOptions};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::builtins::{resolve_path, strip_verbatim_prefix, wildcard_match_case};
use crate::value::Value;

use super::{DotNetCtx, DotNetError, DotNetRegistry, DotNetType};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn register(reg: &mut DotNetRegistry) {
    reg.register(PathType);
    reg.register(FileType);
    reg.register(FileInfoType);
    reg.register(DirectoryType);
}

pub fn extract_bytes(val: &Value) -> Result<Vec<u8>, DotNetError> {
    match val {
        Value::RawBytes(b) => Ok(b.clone()),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for it in items {
                let n = it
                    .to_i64()
                    .ok_or_else(|| DotNetError::arg("Expected byte array element"))?;
                out.push((n & 0xff) as u8);
            }
            Ok(out)
        }
        Value::Int(n) => Ok(vec![(*n & 0xff) as u8]),
        Value::String(s) => Ok(s.as_bytes().to_vec()),
        _ => Err(DotNetError::arg("Expected byte array")),
    }
}

pub fn bytes_to_value(bytes: &[u8]) -> Value {
    Value::Array(bytes.iter().map(|&b| Value::Int(b as i64)).collect())
}

// --- [System.IO.Path] ---

struct PathType;

impl DotNetType for PathType {
    fn full_name(&self) -> &'static str {
        "System.IO.Path"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["io.path", "path"]
    }

    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        match prop.to_ascii_lowercase().as_str() {
            "directoryseparatorchar" => Ok(Value::String(std::path::MAIN_SEPARATOR.to_string())),
            "altdirectoryseparatorchar" => Ok(Value::String("/".into())),
            "pathseparator" => Ok(Value::String(if cfg!(windows) { ";" } else { ":" }.into())),
            "volumeseparatorchar" => {
                Ok(Value::String(if cfg!(windows) { ":" } else { "/" }.into()))
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: prop.into(),
            }),
        }
    }

    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "combine" | "join" => {
                let is_join = method.eq_ignore_ascii_case("join");
                let mut segments: Vec<String> = Vec::new();
                for a in args {
                    match a {
                        Value::Array(items) => {
                            for it in items {
                                segments.push(it.to_ps_string());
                            }
                        }
                        other => segments.push(other.to_ps_string()),
                    }
                }
                let mut acc = PathBuf::new();
                for seg in segments {
                    if seg.is_empty() {
                        continue;
                    }
                    let p = Path::new(&seg);
                    if !is_join && p.is_absolute() {
                        acc = p.to_path_buf();
                    } else if acc.as_os_str().is_empty() {
                        acc = p.to_path_buf();
                    } else if is_join {
                        let trimmed = seg.trim_start_matches(['\\', '/']);
                        acc.push(trimmed);
                    } else {
                        acc.push(p);
                    }
                }
                Ok(Value::String(acc.to_string_lossy().into_owned()))
            }
            "getfilename" => {
                let raw = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                if raw.ends_with('\\') || raw.ends_with('/') {
                    return Ok(Value::String(String::new()));
                }
                let name = Path::new(&raw)
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Ok(Value::String(name))
            }
            "getfilenamewithoutextension" => {
                let raw = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                if raw.ends_with('\\') || raw.ends_with('/') {
                    return Ok(Value::String(String::new()));
                }
                let stem = Path::new(&raw)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Ok(Value::String(stem))
            }
            "getextension" => {
                let raw = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let ext = Path::new(&raw)
                    .extension()
                    .map(|s| format!(".{}", s.to_string_lossy()))
                    .unwrap_or_default();
                Ok(Value::String(ext))
            }
            "hasextension" => {
                let raw = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                Ok(Value::Bool(Path::new(&raw).extension().is_some()))
            }
            "getdirectoryname" => {
                let raw = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let dir = Path::new(&raw)
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Ok(Value::String(dir))
            }
            "getfullpath" => {
                let raw = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let base = args
                    .get(1)
                    .map(|v| PathBuf::from(v.to_ps_string()))
                    .unwrap_or_else(|| ctx.cwd.to_path_buf());
                let resolved = resolve_path(&base, &raw);
                let normalized = normalize_lexical(&resolved);
                Ok(Value::String(
                    strip_verbatim_prefix(&normalized)
                        .to_string_lossy()
                        .into_owned(),
                ))
            }
            "getrelativepath" => {
                if args.len() < 2 {
                    return Err(DotNetError::arg("Path.GetRelativePath expects 2 arguments"));
                }
                let rel_to = normalize_lexical(&resolve_path(ctx.cwd, &args[0].to_ps_string()));
                let target = normalize_lexical(&resolve_path(ctx.cwd, &args[1].to_ps_string()));
                Ok(Value::String(compute_relative_path(&rel_to, &target)))
            }
            "changeextension" => {
                let raw = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let mut pb = PathBuf::from(&raw);
                match args.get(1) {
                    None | Some(Value::Null) => {
                        pb.set_extension("");
                    }
                    Some(ext_v) => {
                        let ext = ext_v.to_ps_string();
                        pb.set_extension(ext.trim_start_matches('.'));
                    }
                }
                Ok(Value::String(pb.to_string_lossy().into_owned()))
            }
            "ispathrooted" | "ispathfullyqualified" => {
                let raw = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let p = Path::new(&raw);
                let rooted = if method.eq_ignore_ascii_case("ispathfullyqualified") {
                    p.is_absolute()
                } else {
                    p.is_absolute() || raw.starts_with('\\') || raw.starts_with('/')
                };
                Ok(Value::Bool(rooted))
            }
            "gettemppath" => {
                let mut s = std::env::temp_dir().to_string_lossy().into_owned();
                if !s.ends_with(std::path::MAIN_SEPARATOR) {
                    s.push(std::path::MAIN_SEPARATOR);
                }
                Ok(Value::String(s))
            }
            "gettempfilename" => {
                let dir = std::env::temp_dir();
                let pid = std::process::id();
                for _ in 0..1024 {
                    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
                    let nanos = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.subsec_nanos())
                        .unwrap_or(0);
                    let candidate = dir.join(format!("tmp{:x}_{:x}_{}.tmp", pid, nanos, seq));
                    match OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&candidate)
                    {
                        Ok(_) => {
                            return Ok(Value::String(candidate.to_string_lossy().into_owned()));
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                        Err(e) => return Err(DotNetError::io(e.to_string())),
                    }
                }
                Err(DotNetError::io("Failed to allocate unique temp file"))
            }
            "getrandomfilename" => {
                let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let hash = nanos ^ ((std::process::id() as u128) << 32) ^ (seq as u128);
                const ALPH: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
                let mut name = String::with_capacity(12);
                let mut v = hash;
                for i in 0..11 {
                    if i == 8 {
                        name.push('.');
                    }
                    name.push(ALPH[(v % ALPH.len() as u128) as usize] as char);
                    v = v.wrapping_div(36).wrapping_add(0x9e3779b9);
                }
                Ok(Value::String(name))
            }
            "getinvalidfilenamechars" => {
                let chars: &[char] = if cfg!(windows) {
                    &['"', '<', '>', '|', '\0', ':', '*', '?', '\\', '/']
                } else {
                    &['\0', '/']
                };
                Ok(Value::Array(
                    chars.iter().map(|c| Value::String(c.to_string())).collect(),
                ))
            }
            "getinvalidpathchars" => {
                let chars: &[char] = if cfg!(windows) {
                    &['|', '\0', '<', '>']
                } else {
                    &['\0']
                };
                Ok(Value::Array(
                    chars.iter().map(|c| Value::String(c.to_string())).collect(),
                ))
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn compute_relative_path(base: &Path, target: &Path) -> String {
    let base_comps: Vec<Component<'_>> = base.components().collect();
    let target_comps: Vec<Component<'_>> = target.components().collect();

    let mut common = 0usize;
    while common < base_comps.len() && common < target_comps.len() {
        let same = if cfg!(windows) {
            base_comps[common]
                .as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&target_comps[common].as_os_str().to_string_lossy())
        } else {
            base_comps[common] == target_comps[common]
        };
        if !same {
            break;
        }
        common += 1;
    }

    if common == 0 {
        return target.to_string_lossy().into_owned();
    }

    let mut rel = PathBuf::new();
    for _ in common..base_comps.len() {
        rel.push("..");
    }
    for comp in &target_comps[common..] {
        rel.push(comp.as_os_str());
    }
    if rel.as_os_str().is_empty() {
        ".".into()
    } else {
        rel.to_string_lossy().into_owned()
    }
}

// --- [System.IO.File] ---

struct FileType;

impl DotNetType for FileType {
    fn full_name(&self) -> &'static str {
        "System.IO.File"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["io.file", "file"]
    }

    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        let get_path = |idx: usize| -> Result<PathBuf, DotNetError> {
            let raw = args
                .get(idx)
                .map(|v| v.to_ps_string())
                .ok_or_else(|| DotNetError::arg("File method requires a path argument"))?;
            Ok(resolve_path(ctx.cwd, &raw))
        };

        match method.to_ascii_lowercase().as_str() {
            "exists" => {
                let p = get_path(0)?;
                Ok(Value::Bool(p.is_file()))
            }
            "readalltext" => {
                let p = get_path(0)?;
                let text = fs::read_to_string(&p).map_err(map_io_err)?;
                Ok(Value::String(text))
            }
            "readalllines" => {
                let p = get_path(0)?;
                let text = fs::read_to_string(&p).map_err(map_io_err)?;
                let lines: Vec<Value> =
                    text.lines().map(|l| Value::String(l.to_string())).collect();
                Ok(Value::Array(lines))
            }
            "readallbytes" => {
                let p = get_path(0)?;
                let bytes = fs::read(&p).map_err(map_io_err)?;
                Ok(bytes_to_value(&bytes))
            }
            "writealltext" => {
                let p = get_path(0)?;
                match args.get(1) {
                    Some(Value::String(text)) => {
                        fs::write(&p, text.as_bytes()).map_err(map_io_err)?;
                    }
                    Some(other) => {
                        let text = other.to_ps_string();
                        fs::write(&p, text.as_bytes()).map_err(map_io_err)?;
                    }
                    None => {
                        fs::write(&p, b"").map_err(map_io_err)?;
                    }
                }
                Ok(Value::Null)
            }
            "writealllines" => {
                let p = get_path(0)?;
                let eol = if cfg!(windows) { "\r\n" } else { "\n" };
                let lines: Vec<String> = match args.get(1) {
                    Some(Value::Array(items)) => items.iter().map(|v| v.to_ps_string()).collect(),
                    Some(other) => vec![other.to_ps_string()],
                    None => Vec::new(),
                };
                let mut content = lines.join(eol);
                if !lines.is_empty() {
                    content.push_str(eol);
                }
                fs::write(&p, content.as_bytes()).map_err(map_io_err)?;
                Ok(Value::Null)
            }
            "writeallbytes" => {
                let p = get_path(0)?;
                let bytes = match args.get(1) {
                    Some(v) => extract_bytes(v)?,
                    None => Vec::new(),
                };
                fs::write(&p, &bytes).map_err(map_io_err)?;
                Ok(Value::Null)
            }
            "appendalltext" => {
                use std::io::Write;
                let p = get_path(0)?;
                let text = args.get(1).map(|v| v.to_ps_string()).unwrap_or_default();
                let mut f = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&p)
                    .map_err(map_io_err)?;
                f.write_all(text.as_bytes()).map_err(map_io_err)?;
                Ok(Value::Null)
            }
            "copy" => {
                let src = get_path(0)?;
                let dst = get_path(1)?;
                let overwrite = args.get(2).is_some_and(|v| v.is_truthy());
                if !overwrite && dst.exists() {
                    return Err(DotNetError::io(format!(
                        "The file '{}' already exists.",
                        dst.display()
                    )));
                }
                fs::copy(&src, &dst).map_err(map_io_err)?;
                Ok(Value::Null)
            }
            "move" => {
                let src = get_path(0)?;
                let dst = get_path(1)?;
                let overwrite = args.get(2).is_some_and(|v| v.is_truthy());
                if !overwrite && dst.exists() {
                    return Err(DotNetError::io(format!(
                        "Cannot create a file when '{}' already exists.",
                        dst.display()
                    )));
                }
                fs::rename(&src, &dst).map_err(map_io_err)?;
                Ok(Value::Null)
            }
            "delete" => {
                let p = get_path(0)?;
                match fs::remove_file(&p) {
                    Ok(()) => Ok(Value::Null),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
                    Err(e) => Err(map_io_err(e)),
                }
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }
}

// --- [System.IO.Directory] ---

struct DirectoryType;

impl DotNetType for DirectoryType {
    fn full_name(&self) -> &'static str {
        "System.IO.Directory"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["io.directory", "directory"]
    }

    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        let get_path = |idx: usize| -> Result<PathBuf, DotNetError> {
            let raw = args
                .get(idx)
                .map(|v| v.to_ps_string())
                .ok_or_else(|| DotNetError::arg("Directory method requires a path argument"))?;
            Ok(resolve_path(ctx.cwd, &raw))
        };

        match method.to_ascii_lowercase().as_str() {
            "exists" => {
                let p = get_path(0)?;
                Ok(Value::Bool(p.is_dir()))
            }
            "createdirectory" => {
                let p = get_path(0)?;
                fs::create_dir_all(&p).map_err(map_io_err)?;
                if let Some(entry) = crate::value::make_fs_entry(&p, ctx.cwd) {
                    Ok(Value::FsEntry(entry))
                } else {
                    Ok(Value::String(p.to_string_lossy().into_owned()))
                }
            }
            "delete" => {
                let p = get_path(0)?;
                let recursive = args.get(1).is_some_and(|v| v.is_truthy());
                if recursive {
                    fs::remove_dir_all(&p).map_err(map_io_err)?;
                } else {
                    fs::remove_dir(&p).map_err(map_io_err)?;
                }
                Ok(Value::Null)
            }
            "getcurrentdirectory" => Ok(Value::String(
                strip_verbatim_prefix(ctx.cwd)
                    .to_string_lossy()
                    .into_owned(),
            )),
            "getfiles" | "getdirectories" | "getfilesystementries" => {
                let p = get_path(0)?;
                let pat = args
                    .get(1)
                    .map(|v| v.to_ps_string())
                    .unwrap_or_else(|| "*".into());
                let want_files = !method.eq_ignore_ascii_case("getdirectories");
                let want_dirs = !method.eq_ignore_ascii_case("getfiles");
                let rd = fs::read_dir(&p).map_err(map_io_err)?;
                let mut out = Vec::new();
                for entry in rd.flatten() {
                    let ep = entry.path();
                    let Ok(ft) = entry.file_type() else { continue };
                    let is_dir = ft.is_dir();
                    if (is_dir && !want_dirs) || (!is_dir && !want_files) {
                        continue;
                    }
                    let fname = entry.file_name().to_string_lossy().into_owned();
                    if wildcard_match_case(&pat, &fname, false) {
                        out.push(Value::String(ep.to_string_lossy().into_owned()));
                    }
                }
                Ok(Value::Array(out))
            }
            "move" => {
                let src = get_path(0)?;
                let dst = get_path(1)?;
                fs::rename(&src, &dst).map_err(map_io_err)?;
                Ok(Value::Null)
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }
}

fn map_io_err(e: std::io::Error) -> DotNetError {
    match e.kind() {
        std::io::ErrorKind::NotFound => {
            DotNetError::runtime("System.IO.FileNotFoundException", e.to_string())
        }
        std::io::ErrorKind::PermissionDenied => {
            DotNetError::runtime("System.UnauthorizedAccessException", e.to_string())
        }
        _ => DotNetError::io(e.to_string()),
    }
}

// --- [System.IO.FileInfo] ---

struct FileInfoType;

impl DotNetType for FileInfoType {
    fn full_name(&self) -> &'static str {
        "System.IO.FileInfo"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["io.fileinfo", "fileinfo"]
    }

    fn construct(&self, args: &[Value], ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        let raw = args
            .first()
            .map(|v| v.to_ps_string())
            .ok_or_else(|| DotNetError::arg("FileInfo::new expects a path argument"))?;
        let p = PathBuf::from(&raw);
        let full = resolve_path(ctx.cwd, &raw);
        if let Some(mut entry) = crate::value::make_fs_entry(&full, ctx.cwd) {
            entry.path = p;
            return Ok(Value::FsEntry(entry));
        }
        let file_name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| raw.clone());
        let parent = p.parent().unwrap_or(ctx.cwd).to_path_buf();
        Ok(Value::FsEntry(crate::value::FsEntry {
            path: p,
            parent,
            rel_name: raw,
            file_name,
            is_dir: false,
            len: 0,
            mtime: std::time::SystemTime::UNIX_EPOCH,
            attrs: 0,
        }))
    }
}
