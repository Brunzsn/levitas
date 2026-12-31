#![forbid(unsafe_code)]

//! Bundled native module `std.fs` (SPEC 10.5): filesystem access with
//! path helpers, text/binary whole-file operations, directory operations,
//! local file handles, streaming line/chunk iterator host values, and the
//! standard-error output gap. Every filesystem failure is an ordinary
//! catchable error (kind `"io"`); operating on a closed file handle raises
//! kind `"host"` (SPEC 10.5), and argument errors follow the host API's
//! checked-conversion rules (kind `"type"`/`"value"`). File handles and
//! their iterators are local host values (not transferable across
//! isolates/channels, SPEC 10.6) and release their OS file when the last
//! handle (or an explicit `close()`) drops.

use levitas_core::host::{
    Arity, HostContext, HostDescriptor, HostError, HostType, NativeModule, NativeResult,
};
use levitas_core::value::Value;
use levitas_std_util::{
    bytes_arg, cached_descriptor, integer_arg, string_arg, MissingReader,
};
use std::cell::RefCell;
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

fn io_error(op: &str, path: &str, err: std::io::Error) -> HostError {
    HostError::io(format!("{} '{}': {}", op, path, err))
}

fn closed_file_error(path: &str) -> HostError {
    HostError::host(format!("file '{}' is closed", path))
}

// ---- path helpers ---------------------------------------------------------

/// Valid UTF-8 borrows the caller's slice and builds the result with
/// `Value::str`: results of at most 16 bytes copy into the inline
/// `Rc<StrVal>` payload, while longer ones allocate a heap `String`
/// buffer plus that payload allocation. Non-UTF-8 OS strings take the
/// lossy fallback through `Value::str_owned`, which moves long buffers
/// as-is and inlines short ones.
fn os_str_value(part: &OsStr) -> Value {
    match part.to_str() {
        Some(text) => Value::str(text),
        None => Value::str_owned(part.to_string_lossy().into_owned()),
    }
}

fn join_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    // One argument: PathBuf::from(arg) round-trips to the identical
    // string, so share the caller's string Value with no allocation.
    if args.len() == 1 {
        string_arg(&args[0], "join", "argument")?;
        return Ok(args[0].clone());
    }
    // Pre-size to an upper bound on the final length: the total input
    // bytes plus one separator byte per push. A push adds at most one
    // separator; an absolute (or Windows prefixed/rooted) component
    // replaces the prefix but its bytes are already counted, so the
    // buffer never reallocates. All pushes keep PathBuf::push semantics
    // exactly (no hand-built joining).
    let mut capacity = args.len().saturating_sub(1);
    for arg in args {
        if let Value::Str(s) = arg {
            capacity = capacity.saturating_add(s.len());
        }
    }
    let mut initial = OsString::with_capacity(capacity);
    initial.push(string_arg(&args[0], "join", "argument")?);
    let mut out = PathBuf::from(initial);
    for arg in &args[1..] {
        out.push(string_arg(arg, "join", "argument")?);
    }
    // Every input is a valid-UTF-8 &str and push adds only
    // separators, so into_string succeeds and reuses the PathBuf
    // buffer as a temporary String. Value::str_owned moves strings
    // longer than 16 bytes into the heap variant without copying or
    // reallocating that buffer, and copies shorter strings inline
    // while dropping the buffer; the OsString/PathBuf buffer plus the
    // Rc<StrVal> payload box is 2 allocations in total, with no
    // PathBuf growth. The lossy arm is unreachable from &str inputs;
    // it keeps lossy conversion for any non-UTF-8 OS string.
    match out.into_os_string().into_string() {
        Ok(text) => Ok(Value::str_owned(text)),
        Err(os) => Ok(Value::str_owned(os.to_string_lossy().into_owned())),
    }
}

fn basename_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let path = string_arg(&args[0], "basename", "argument")?;
    match Path::new(path).components().next_back() {
        Some(Component::Normal(part)) => match part.to_str() {
            // Components borrow subslices of the input &str; equal
            // pointer + length proves the component is the whole
            // input (trailing-separator inputs such as "foo/" differ
            // in length), so the caller's Value can be shared.
            Some(name) if name.as_ptr() == path.as_ptr() && name.len() == path.len() => {
                Ok(args[0].clone())
            }
            Some(name) => Ok(Value::str(name)),
            None => Ok(os_str_value(part)),
        },
        Some(Component::ParentDir) => Ok(Value::str("..")),
        Some(Component::CurDir) => Ok(Value::str(".")),
        _ => Ok(Value::str("")),
    }
}

fn dirname_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let path = string_arg(&args[0], "dirname", "argument")?;
    let p = Path::new(path);
    match p.parent() {
        Some(parent) => Ok(os_str_value(parent.as_os_str())),
        None if p.has_root() => Ok(Value::str(path)),
        None => Ok(Value::str("")),
    }
}

fn extension_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let path = string_arg(&args[0], "extension", "argument")?;
    match Path::new(path).extension() {
        Some(ext) => Ok(os_str_value(ext)),
        None => Ok(Value::str("")),
    }
}

// ---- whole-file operations ------------------------------------------------

fn read_text_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let path = string_arg(&args[0], "read_text", "argument")?;
    let text = std::fs::read_to_string(path)
        .map_err(|e| io_error("cannot read", path, e))?;
    Ok(Value::str_owned(text))
}

fn write_text_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let path = string_arg(&args[0], "write_text", "path")?;
    let text = string_arg(&args[1], "write_text", "text")?;
    std::fs::write(path, text.as_bytes()).map_err(|e| io_error("cannot write", path, e))?;
    Ok(Value::None)
}

fn append_text_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let path = string_arg(&args[0], "append_text", "path")?;
    let text = string_arg(&args[1], "append_text", "text")?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| io_error("cannot append to", path, e))?;
    file.write_all(text.as_bytes())
        .map_err(|e| io_error("cannot append to", path, e))?;
    Ok(Value::None)
}

fn read_bytes_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let path = string_arg(&args[0], "read_bytes", "argument")?;
    let data = std::fs::read(path).map_err(|e| io_error("cannot read", path, e))?;
    Ok(Value::bytes(data))
}

fn write_bytes_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let path = string_arg(&args[0], "write_bytes", "path")?;
    let data = bytes_arg(&args[1], "write_bytes", "data")?;
    std::fs::write(path, data).map_err(|e| io_error("cannot write", path, e))?;
    Ok(Value::None)
}

fn append_bytes_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let path = string_arg(&args[0], "append_bytes", "path")?;
    let data = bytes_arg(&args[1], "append_bytes", "data")?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| io_error("cannot append to", path, e))?;
    file.write_all(data)
        .map_err(|e| io_error("cannot append to", path, e))?;
    Ok(Value::None)
}

// ---- directory and path operations ---------------------------------------

fn exists_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let path = string_arg(&args[0], "exists", "argument")?;
    Ok(Value::Bool(Path::new(path).exists()))
}

fn remove_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let path = string_arg(&args[0], "remove", "argument")?;
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|e| io_error("cannot remove", path, e))?;
    let result = if metadata.is_dir() {
        std::fs::remove_dir(path)
    } else {
        std::fs::remove_file(path)
    };
    result.map_err(|e| io_error("cannot remove", path, e))?;
    Ok(Value::None)
}

fn rename_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let from = string_arg(&args[0], "rename", "from path")?;
    let to = string_arg(&args[1], "rename", "to path")?;
    std::fs::rename(from, to)
        .map_err(|e| HostError::io(format!("cannot rename '{}' to '{}': {}", from, to, e)))?;
    Ok(Value::None)
}

fn list_dir_impl(path: &str, func: &str) -> NativeResult {
    let entries = std::fs::read_dir(path)
        .map_err(|e| HostError::io(format!("{}() cannot list '{}': {}", func, path, e)))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry
            .map_err(|e| HostError::io(format!("{}() cannot list '{}': {}", func, path, e)))?;
        // file_name() is an owned OsString: into_string reuses its
        // buffer when valid UTF-8; lossy runs only on the fallback.
        names.push(match entry.file_name().into_string() {
            Ok(name) => name,
            Err(os) => os.to_string_lossy().into_owned(),
        });
    }
    names.sort();
    Ok(Value::list(names.into_iter().map(Value::str_owned).collect()))
}

fn list_dir_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let path = string_arg(&args[0], "list_dir", "argument")?;
    list_dir_impl(path, "list_dir")
}

fn read_dir_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let path = string_arg(&args[0], "read_dir", "argument")?;
    list_dir_impl(path, "read_dir")
}

fn mkdir_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let path = string_arg(&args[0], "mkdir", "argument")?;
    std::fs::create_dir(path).map_err(|e| io_error("cannot create directory", path, e))?;
    Ok(Value::None)
}

fn mkdir_all_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let path = string_arg(&args[0], "mkdir_all", "argument")?;
    std::fs::create_dir_all(path).map_err(|e| io_error("cannot create directory", path, e))?;
    Ok(Value::None)
}

fn cwd_fn(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    let dir = std::env::current_dir()
        .map_err(|e| HostError::io(format!("cannot get current directory: {}", e)))?;
    // Reuse the current_dir buffer as the result String.
    match dir.into_os_string().into_string() {
        Ok(text) => Ok(Value::str_owned(text)),
        Err(_) => Err(HostError::io("current directory is not valid UTF-8")),
    }
}

// ---- standard error -------------------------------------------------------

fn stderr_fn(ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let mut text = String::with_capacity(args.len().saturating_add(1));
    for (i, arg) in args.iter().enumerate() {
        if i > 0 {
            text.push(' ');
        }
        write!(&mut text, "{}", arg).expect("writing into a String cannot fail");
    }
    text.push('\n');
    ctx.write_stderr(&text)?;
    ctx.flush_stderr()?;
    Ok(Value::None)
}

// ---- file handles ---------------------------------------------------------

struct ModeFlags {
    readable: bool,
    writable: bool,
    create: bool,
    truncate: bool,
    append: bool,
}

fn parse_mode(mode: &str) -> Option<ModeFlags> {
    let flags = match mode {
        "r" => ModeFlags { readable: true, writable: false, create: false, truncate: false, append: false },
        "w" => ModeFlags { readable: false, writable: true, create: true, truncate: true, append: false },
        "a" => ModeFlags { readable: false, writable: true, create: true, truncate: false, append: true },
        "r+" => ModeFlags { readable: true, writable: true, create: false, truncate: false, append: false },
        "w+" => ModeFlags { readable: true, writable: true, create: true, truncate: true, append: false },
        "a+" => ModeFlags { readable: true, writable: true, create: true, truncate: false, append: true },
        _ => return None,
    };
    Some(flags)
}

struct FileState {
    file: Option<File>,
    readable: bool,
    writable: bool,
    buf: Vec<u8>,
    pos: usize,
}

struct FileInner {
    path: String,
    state: RefCell<FileState>,
}

impl FileInner {
    fn open(path: &str, mode: &str) -> Result<Rc<FileInner>, HostError> {
        let flags = parse_mode(mode)
            .ok_or_else(|| HostError::value(format!("open() invalid mode '{}'", mode)))?;
        let mut options = OpenOptions::new();
        options.read(flags.readable).write(flags.writable);
        if flags.create {
            options.create(true);
        }
        if flags.truncate {
            options.truncate(true);
        }
        if flags.append {
            options.append(true);
        }
        let file = options
            .open(path)
            .map_err(|e| io_error("cannot open", path, e))?;
        Ok(Rc::new(FileInner {
            path: path.to_string(),
            state: RefCell::new(FileState {
                file: Some(file),
                readable: flags.readable,
                writable: flags.writable,
                buf: Vec::new(),
                pos: 0,
            }),
        }))
    }
}

impl FileState {
    fn read_line_bytes(&mut self, path: &str) -> Result<Option<Vec<u8>>, HostError> {
        if self.file.is_none() {
            return Err(closed_file_error(path));
        }
        if !self.readable {
            return Err(HostError::io(format!("file '{}' is not open for reading", path)));
        }
        levitas_std_util::read_line_bytes(
            &mut self.file,
            &mut self.buf,
            &mut self.pos,
            MissingReader::Error,
            |e| io_error("cannot read", path, e),
            || closed_file_error(path),
        )
    }

    fn read_up_to(&mut self, path: &str, max: Option<usize>) -> Result<Vec<u8>, HostError> {
        if self.file.is_none() {
            return Err(closed_file_error(path));
        }
        if !self.readable {
            return Err(HostError::io(format!("file '{}' is not open for reading", path)));
        }
        levitas_std_util::read_up_to(
            &mut self.file,
            &mut self.buf,
            &mut self.pos,
            max,
            MissingReader::Error,
            |e| io_error("cannot read", path, e),
            || closed_file_error(path),
        )
    }

    fn write_all_bytes(&mut self, path: &str, data: &[u8]) -> Result<(), HostError> {
        if self.file.is_none() {
            return Err(closed_file_error(path));
        }
        if !self.writable {
            return Err(HostError::io(format!("file '{}' is not open for writing", path)));
        }
        let unread = self.buf.len() - self.pos;
        if unread > 0 {
            if let Some(file) = self.file.as_mut() {
                file.seek(SeekFrom::Current(-(unread as i64)))
                    .map_err(|e| io_error("cannot write", path, e))?;
            }
        }
        self.buf.clear();
        self.pos = 0;
        let file = match self.file.as_mut() {
            Some(file) => file,
            None => return Err(closed_file_error(path)),
        };
        file.write_all(data)
            .map_err(|e| io_error("cannot write", path, e))?;
        Ok(())
    }

    fn flush_file(&mut self, path: &str) -> Result<(), HostError> {
        let file = match self.file.as_mut() {
            Some(file) => file,
            None => return Err(closed_file_error(path)),
        };
        file.flush().map_err(|e| io_error("cannot flush", path, e))
    }
}

fn close_inner(inner: &FileInner) -> Result<(), HostError> {
    let mut state = inner.state.borrow_mut();
    if let Some(file) = state.file.take() {
        drop(file);
    }
    state.buf.clear();
    state.pos = 0;
    Ok(())
}

fn decode_utf8(path: &str, bytes: Vec<u8>) -> Result<String, HostError> {
    String::from_utf8(bytes).map_err(|_| {
        HostError::io(format!(
            "cannot read '{}': stream did not contain valid UTF-8",
            path
        ))
    })
}

struct FileHandle {
    inner: Rc<FileInner>,
}

fn file_display(file: &FileHandle) -> String {
    format!("<file {}>", file.inner.path)
}

fn ensure_open(file: &FileHandle) -> Result<(), HostError> {
    if file.inner.state.borrow().file.is_none() {
        return Err(closed_file_error(&file.inner.path));
    }
    Ok(())
}

fn file_path_prop(_ctx: &mut dyn HostContext, file: &FileHandle) -> NativeResult {
    ensure_open(file)?;
    Ok(Value::str(&file.inner.path))
}

fn file_read(_ctx: &mut dyn HostContext, file: &FileHandle, args: &[Value]) -> NativeResult {
    ensure_open(file)?;
    let max = if args.is_empty() {
        None
    } else {
        Some(integer_arg(&args[0], "read", "count", 0)?)
    };
    let mut state = file.inner.state.borrow_mut();
    let bytes = state.read_up_to(&file.inner.path, max)?;
    drop(state);
    Ok(Value::bytes(bytes))
}

fn file_read_text(_ctx: &mut dyn HostContext, file: &FileHandle, _args: &[Value]) -> NativeResult {
    ensure_open(file)?;
    let mut state = file.inner.state.borrow_mut();
    let bytes = state.read_up_to(&file.inner.path, None)?;
    drop(state);
    let text = decode_utf8(&file.inner.path, bytes)?;
    Ok(Value::str_owned(text))
}

fn file_read_bytes(_ctx: &mut dyn HostContext, file: &FileHandle, _args: &[Value]) -> NativeResult {
    ensure_open(file)?;
    let mut state = file.inner.state.borrow_mut();
    let bytes = state.read_up_to(&file.inner.path, None)?;
    drop(state);
    Ok(Value::bytes(bytes))
}

fn file_read_line(_ctx: &mut dyn HostContext, file: &FileHandle, _args: &[Value]) -> NativeResult {
    ensure_open(file)?;
    let mut state = file.inner.state.borrow_mut();
    let line = state.read_line_bytes(&file.inner.path)?;
    drop(state);
    match line {
        Some(bytes) => Ok(Value::str_owned(decode_utf8(&file.inner.path, bytes)?)),
        None => Ok(Value::None),
    }
}

fn file_write_text(_ctx: &mut dyn HostContext, file: &FileHandle, args: &[Value]) -> NativeResult {
    ensure_open(file)?;
    let text = string_arg(&args[0], "write_text", "argument")?;
    let mut state = file.inner.state.borrow_mut();
    state.write_all_bytes(&file.inner.path, text.as_bytes())?;
    Ok(Value::None)
}

fn file_write_bytes(_ctx: &mut dyn HostContext, file: &FileHandle, args: &[Value]) -> NativeResult {
    ensure_open(file)?;
    let data = bytes_arg(&args[0], "write_bytes", "argument")?;
    let mut state = file.inner.state.borrow_mut();
    state.write_all_bytes(&file.inner.path, data)?;
    Ok(Value::None)
}

fn file_flush(_ctx: &mut dyn HostContext, file: &FileHandle, _args: &[Value]) -> NativeResult {
    ensure_open(file)?;
    let mut state = file.inner.state.borrow_mut();
    state.flush_file(&file.inner.path)?;
    Ok(Value::None)
}

fn file_lines(_ctx: &mut dyn HostContext, file: &FileHandle, _args: &[Value]) -> NativeResult {
    ensure_open(file)?;
    lines_descriptor()?.wrap(LinesIter {
        inner: file.inner.clone(),
    })
}

fn file_chunks(_ctx: &mut dyn HostContext, file: &FileHandle, args: &[Value]) -> NativeResult {
    ensure_open(file)?;
    let size = integer_arg(&args[0], "chunks", "size", 1)?;
    chunks_descriptor()?.wrap(ChunksIter {
        inner: file.inner.clone(),
        size,
    })
}

fn file_close(file: &FileHandle) -> Result<(), HostError> {
    close_inner(&file.inner)
}

// ---- streaming iterators --------------------------------------------------

struct LinesIter {
    inner: Rc<FileInner>,
}

struct ChunksIter {
    inner: Rc<FileInner>,
    size: usize,
}

fn lines_step(iter: &LinesIter) -> Result<Option<Value>, HostError> {
    let mut state = iter.inner.state.borrow_mut();
    let line = state.read_line_bytes(&iter.inner.path)?;
    drop(state);
    match line {
        Some(bytes) => Ok(Some(Value::str_owned(decode_utf8(&iter.inner.path, bytes)?))),
        None => Ok(None),
    }
}

fn lines_close(iter: &LinesIter) -> Result<(), HostError> {
    close_inner(&iter.inner)
}

fn chunks_step(iter: &ChunksIter) -> Result<Option<Value>, HostError> {
    let mut state = iter.inner.state.borrow_mut();
    let bytes = state.read_up_to(&iter.inner.path, Some(iter.size))?;
    drop(state);
    if bytes.is_empty() {
        Ok(None)
    } else {
        Ok(Some(Value::bytes(bytes)))
    }
}

fn chunks_close(iter: &ChunksIter) -> Result<(), HostError> {
    close_inner(&iter.inner)
}

// ---- host descriptors -----------------------------------------------------

fn build_file_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    HostType::<FileHandle>::new("file")
        .display(file_display)
        .property("path", file_path_prop)
        .mutating_method("read", Arity::Range(0, Some(1)), file_read)
        .mutating_method("read_text", Arity::Exact(0), file_read_text)
        .mutating_method("read_bytes", Arity::Exact(0), file_read_bytes)
        .mutating_method("read_line", Arity::Exact(0), file_read_line)
        .mutating_method("write_text", Arity::Exact(1), file_write_text)
        .mutating_method("write_bytes", Arity::Exact(1), file_write_bytes)
        .mutating_method("flush", Arity::Exact(0), file_flush)
        .mutating_method("lines", Arity::Exact(0), file_lines)
        .mutating_method("chunks", Arity::Exact(1), file_chunks)
        .close(file_close)
        .build()
}

fn build_lines_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    HostType::<LinesIter>::new("lines_iter")
        .display(|_| "<host lines>".to_string())
        .iterator(lines_step)
        .close(lines_close)
        .build()
}

fn build_chunks_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    HostType::<ChunksIter>::new("chunks_iter")
        .display(|_| "<host chunks>".to_string())
        .iterator(chunks_step)
        .close(chunks_close)
        .build()
}

thread_local! {
    // Host descriptors are immutable function-pointer tables. They are
    // per-thread because the host API wraps them in Rc; building one
    // per open/file_iter creation dominated file-handle allocation
    // counts. Each isolate thread builds its own copy once.
    static FILE_DESCRIPTOR: RefCell<Option<Rc<HostDescriptor>>> = const { RefCell::new(None) };
    static LINES_DESCRIPTOR: RefCell<Option<Rc<HostDescriptor>>> = const { RefCell::new(None) };
    static CHUNKS_DESCRIPTOR: RefCell<Option<Rc<HostDescriptor>>> = const { RefCell::new(None) };
}

fn file_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    cached_descriptor(&FILE_DESCRIPTOR, build_file_descriptor)
}

fn lines_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    cached_descriptor(&LINES_DESCRIPTOR, build_lines_descriptor)
}

fn chunks_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    cached_descriptor(&CHUNKS_DESCRIPTOR, build_chunks_descriptor)
}

// ---- module exports -------------------------------------------------------

fn open_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let path = string_arg(&args[0], "open", "argument")?;
    let mode = if args.len() > 1 {
        string_arg(&args[1], "open", "mode")?
    } else {
        "r"
    };
    let inner = FileInner::open(path, mode)?;
    file_descriptor()?.wrap(FileHandle { inner })
}

fn lines_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let path = string_arg(&args[0], "lines", "argument")?;
    let inner = FileInner::open(path, "r")?;
    lines_descriptor()?.wrap(LinesIter { inner })
}

fn chunks_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let path = string_arg(&args[0], "chunks", "argument")?;
    let size = integer_arg(&args[1], "chunks", "size", 1)?;
    let inner = FileInner::open(path, "r")?;
    chunks_descriptor()?.wrap(ChunksIter { inner, size })
}

pub fn std_fs_module() -> NativeModule {
    let file_desc = file_descriptor().expect("std.fs file host descriptor must be valid");
    let lines_desc = lines_descriptor().expect("std.fs lines host descriptor must be valid");
    let chunks_desc =
        chunks_descriptor().expect("std.fs chunks host descriptor must be valid");
    NativeModule::new("std.fs")
        .function("join", Arity::Range(1, None), join_fn)
        .function_with_params("basename", Arity::Exact(1), ["path"], basename_fn)
        .function_with_params("dirname", Arity::Exact(1), ["path"], dirname_fn)
        .function_with_params("extension", Arity::Exact(1), ["path"], extension_fn)
        .function_with_params("read_text", Arity::Exact(1), ["path"], read_text_fn)
        .function_with_params("write_text", Arity::Exact(2), ["path", "text"], write_text_fn)
        .function_with_params("append_text", Arity::Exact(2), ["path", "text"], append_text_fn)
        .function_with_params("read_bytes", Arity::Exact(1), ["path"], read_bytes_fn)
        .function_with_params("write_bytes", Arity::Exact(2), ["path", "data"], write_bytes_fn)
        .function_with_params("append_bytes", Arity::Exact(2), ["path", "data"], append_bytes_fn)
        .function_with_params("exists", Arity::Exact(1), ["path"], exists_fn)
        .function_with_params("remove", Arity::Exact(1), ["path"], remove_fn)
        .function("rename", Arity::Exact(2), rename_fn)
        .function_with_params("list_dir", Arity::Exact(1), ["path"], list_dir_fn)
        .function_with_params("read_dir", Arity::Exact(1), ["path"], read_dir_fn)
        .function_with_params("mkdir", Arity::Exact(1), ["path"], mkdir_fn)
        .function_with_params("mkdir_all", Arity::Exact(1), ["path"], mkdir_all_fn)
        .function("cwd", Arity::Exact(0), cwd_fn)
        .function_with_params("open", Arity::Range(1, Some(2)), ["path", "mode"], open_fn)
        .function_with_params("lines", Arity::Exact(1), ["path"], lines_fn)
        .function_with_params("chunks", Arity::Exact(2), ["path", "size"], chunks_fn)
        .function("stderr", Arity::Any, stderr_fn)
        .host_type_builtin(file_desc)
        .host_type_builtin(lines_desc)
        .host_type_builtin(chunks_desc)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestCtx;

    impl HostContext for TestCtx {
        fn call(&mut self, _callee: &Value, _args: &[Value]) -> NativeResult {
            Err(HostError::host("unused"))
        }
        fn callback(&mut self, _callee: &Value) -> levitas_core::Callback {
            panic!("unused callback")
        }
        fn invoke(&mut self, _callback: &levitas_core::Callback, _args: &[Value]) -> NativeResult {
            Err(HostError::host("unused"))
        }
        fn register_cell(&mut self, _cell: &Value) {}
        fn task_spawn(&mut self, _task: &Value) -> NativeResult {
            Err(HostError::host("std.task.spawn is not available in this host context"))
        }
        fn task_yield_now(&mut self) -> NativeResult {
            Err(HostError::host("std.task.yield_now is not available in this host context"))
        }
        fn check_cancelled(&mut self) -> Result<(), HostError> { Ok(()) }
        fn task_cancel(&mut self, _task: &Value) -> NativeResult {
            Err(HostError::host("std.task.cancel is not available in this host context"))
        }
        fn task_scope(&mut self, _callable: &Value, _args: &[Value], _shielded: bool) -> NativeResult {
            Err(HostError::host("std.task.scope is not available in this host context"))
        }
        fn channel_new(&mut self, _capacity: usize) -> NativeResult {
            Err(HostError::host("std.channel.channel is not available in this host context"))
        }
        fn isolate_spawn(&mut self, _callable: &Value, _args: &[Value]) -> NativeResult {
            Err(HostError::host("std.isolate.spawn is not available in this host context"))
        }
        fn interpreter_id(&self) -> u64 {
            1
        }
        fn write_stdout(&mut self, _text: &str) -> Result<(), HostError> { Ok(()) }
        fn flush_stdout(&mut self) -> Result<(), HostError> { Ok(()) }
        fn write_stderr(&mut self, _text: &str) -> Result<(), HostError> { Ok(()) }
        fn flush_stderr(&mut self) -> Result<(), HostError> { Ok(()) }
        fn read_line(&mut self, _buf: &mut String) -> Result<usize, HostError> { Ok(0) }
    }

    fn temp_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "levitas_std_fs_closed_test_{}_{}.txt",
            std::process::id(),
            tag
        ))
    }

    fn assert_closed(err: HostError) {
        assert_eq!(err.kind(), "host");
        assert!(err.message().contains("closed"), "{}", err.message());
    }

    #[test]
    fn closed_underlying_file_rejects_path_and_iterator_methods() {
        let path = temp_path("alias");
        let path_text = path.to_string_lossy().into_owned();
        std::fs::write(&path, b"one\ntwo\n").unwrap();
        let inner = FileInner::open(&path_text, "r").unwrap();
        let handle = FileHandle { inner };
        let mut ctx = TestCtx;

        assert_eq!(
            file_path_prop(&mut ctx, &handle).unwrap(),
            Value::str(&path_text)
        );
        assert!(file_lines(&mut ctx, &handle, &[]).is_ok());
        assert!(file_chunks(&mut ctx, &handle, &[Value::int(4)]).is_ok());

        // Closing through an iterator alias closes the shared FileInner,
        // so the file handle's property and methods must reject the closed
        // handle even though the host handle was never closed. The closed
        // check precedes argument validation for methods that take args.
        let alias = LinesIter {
            inner: handle.inner.clone(),
        };
        lines_close(&alias).unwrap();
        for err in [
            file_path_prop(&mut ctx, &handle).unwrap_err(),
            file_lines(&mut ctx, &handle, &[]).unwrap_err(),
            file_chunks(&mut ctx, &handle, &[Value::int(4)]).unwrap_err(),
            file_chunks(&mut ctx, &handle, &[Value::int(0)]).unwrap_err(),
            file_chunks(&mut ctx, &handle, &[Value::str("bad")]).unwrap_err(),
            file_read(&mut ctx, &handle, &[]).unwrap_err(),
            file_read(&mut ctx, &handle, &[Value::str("bad")]).unwrap_err(),
            file_read_text(&mut ctx, &handle, &[]).unwrap_err(),
            file_read_bytes(&mut ctx, &handle, &[]).unwrap_err(),
            file_read_line(&mut ctx, &handle, &[]).unwrap_err(),
            file_write_text(&mut ctx, &handle, &[Value::int(1)]).unwrap_err(),
            file_write_bytes(&mut ctx, &handle, &[Value::str("bad")]).unwrap_err(),
            file_flush(&mut ctx, &handle, &[]).unwrap_err(),
        ] {
            assert_closed(err);
        }

        std::fs::remove_file(&path).expect("remove temp file");
    }

    #[test]
    fn close_is_idempotent_and_rejects_subsequent_property_reads() {
        let path = temp_path("direct");
        let path_text = path.to_string_lossy().into_owned();
        std::fs::write(&path, b"x").unwrap();
        let inner = FileInner::open(&path_text, "r").unwrap();
        let handle = FileHandle { inner };
        let mut ctx = TestCtx;

        assert!(file_close(&handle).is_ok());
        assert!(file_close(&handle).is_ok());
        assert_closed(file_path_prop(&mut ctx, &handle).unwrap_err());
        assert_closed(file_lines(&mut ctx, &handle, &[]).unwrap_err());
        assert_closed(
            file_chunks(&mut ctx, &handle, &[Value::int(3)]).unwrap_err(),
        );
        assert_closed(
            file_chunks(&mut ctx, &handle, &[Value::int(0)]).unwrap_err(),
        );
        assert_closed(
            file_read(&mut ctx, &handle, &[Value::str("bad")]).unwrap_err(),
        );
        assert_closed(
            file_write_text(&mut ctx, &handle, &[Value::int(1)]).unwrap_err(),
        );
        assert_closed(
            file_write_bytes(&mut ctx, &handle, &[Value::str("bad")]).unwrap_err(),
        );

        std::fs::remove_file(&path).expect("remove temp file");
    }
}
