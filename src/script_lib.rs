use mlua::prelude::{LuaSerdeExt, *};
use rand::distr::{Alphanumeric, SampleString};
use reqwest::header::HeaderMap;
use serde_json::Value;
use std::cell::RefCell;
use std::collections::HashSet;
use std::collections::{HashMap, VecDeque};
use std::os::raw::c_void;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::{
    io::prelude::*,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

struct FetchOptions {
    url: String,
    method: reqwest::Method,
    body: Option<String>,
    headers: Option<reqwest::header::HeaderMap>,
}

pub enum FilterMode {
    Regex(String),
    Exact(String),
}

pub struct LibContext {
    pub process_list: VecDeque<std::process::Child>,
    pub test_frames: Vec<TestFrame>,
    pub after_each_hooks: Vec<LuaFunction>,
    pub running_after_each: bool,
    pub test_filter: Option<FilterMode>,
    pub fail_fast: bool,
    pub stop_requested: bool,
    pub has_failed: bool,
    pub test_file_name: String,
    pub test_file_header_printed: bool,
    pub any_test_file_header_printed: bool,
    pub verbose_print_enabled: bool,
}

pub struct TestFrame {
    test_name: String,
    depth: usize,
    started: bool,
    failed: bool,
    process_start: usize,
}

static EMPTY_ARRAY_MARKER: u8 = 0;

pub fn empty_array_marker() -> LuaLightUserData {
    LuaLightUserData(&EMPTY_ARRAY_MARKER as *const u8 as *mut c_void)
}

fn flush_stdout() {
    std::io::stdout().flush().expect("Failed to flush stdout.");
}

impl LibContext {
    pub fn set_test_file_name(&mut self, test_file_name: String) {
        self.test_file_name = test_file_name;
        self.test_file_header_printed = false;
        self.test_frames.clear();
    }

    fn print_test_file_header(&mut self) {
        if self.test_file_header_printed {
            return;
        }

        if self.any_test_file_header_printed {
            println!();
        }

        println!("📁 {}", self.test_file_name);
        flush_stdout();
        self.test_file_header_printed = true;
        self.any_test_file_header_printed = true;
    }
}

struct ExecBgOptions {
    wait: Option<LuaFunction>,
    save_output_as: Option<String>,
    env: HashMap<String, String>,
}

enum WaitProcessError {
    IoError(std::io::Error),
    LuaError(LuaError),
    TimedOut { stdout: Vec<u8>, stderr: Vec<u8> },
}

enum ProcessOutput {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
}

const WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const READ_POLL_INTERVAL: Duration = Duration::from_millis(100);

fn wait_process_until<F>(
    child: &mut std::process::Child,
    save_output: Option<Arc<Mutex<std::fs::File>>>,
    f: F,
) -> Result<(Option<String>, Option<String>), WaitProcessError>
where
    F: Fn(&[u8], &[u8]) -> LuaResult<bool>,
{
    let Some(receiver) = start_process_output_readers(child, save_output) else {
        return Ok((None, None));
    };

    let mut stdout_result: Vec<u8> = vec![];
    let mut stderr_result: Vec<u8> = vec![];
    let started_at = std::time::Instant::now();

    loop {
        if started_at.elapsed() >= WAIT_TIMEOUT {
            return Err(WaitProcessError::TimedOut {
                stdout: stdout_result,
                stderr: stderr_result,
            });
        };

        match receiver.recv_timeout(READ_POLL_INTERVAL) {
            Ok(Ok(chunk)) => {
                match chunk {
                    ProcessOutput::Stdout(chunk) => stdout_result.extend(&chunk),
                    ProcessOutput::Stderr(chunk) => stderr_result.extend(&chunk),
                }

                if f(&stdout_result, &stderr_result).map_err(WaitProcessError::LuaError)? {
                    return Ok(to_exec_bg_result(stdout_result, stderr_result));
                }
            }
            Ok(Err(err)) => return Err(WaitProcessError::IoError(err)),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if f(&stdout_result, &stderr_result).map_err(WaitProcessError::LuaError)? {
                    return Ok(to_exec_bg_result(stdout_result, stderr_result));
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(WaitProcessError::TimedOut {
                    stdout: stdout_result,
                    stderr: stderr_result,
                });
            }
        }
    }
}

fn start_process_output_readers(
    child: &mut std::process::Child,
    save_output: Option<Arc<Mutex<std::fs::File>>>,
) -> Option<mpsc::Receiver<Result<ProcessOutput, std::io::Error>>> {
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    if stdout.is_none() && stderr.is_none() {
        return None;
    }

    let (sender, receiver) = mpsc::channel();

    if let Some(mut stdout) = stdout {
        let sender = sender.clone();
        let save_output = save_output.clone();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 1024];
            let mut send_output = true;

            loop {
                match stdout.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = buffer[..n].to_vec();
                        if let Err(err) = save_output_chunk(&save_output, &chunk) {
                            if send_output {
                                let _ = sender.send(Err(err));
                            }
                            break;
                        }

                        if send_output && sender.send(Ok(ProcessOutput::Stdout(chunk))).is_err() {
                            send_output = false;
                        }
                    }
                    Err(err) => {
                        if send_output {
                            let _ = sender.send(Err(err));
                        }
                        break;
                    }
                }
            }
        });
    }

    if let Some(mut stderr) = stderr {
        let sender = sender.clone();
        let save_output = save_output.clone();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 1024];
            let mut send_output = true;

            loop {
                match stderr.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = buffer[..n].to_vec();
                        if let Err(err) = save_output_chunk(&save_output, &chunk) {
                            if send_output {
                                let _ = sender.send(Err(err));
                            }
                            break;
                        }

                        if send_output && sender.send(Ok(ProcessOutput::Stderr(chunk))).is_err() {
                            send_output = false;
                        }
                    }
                    Err(err) => {
                        if send_output {
                            let _ = sender.send(Err(err));
                        }
                        break;
                    }
                }
            }
        });
    }
    drop(sender);

    Some(receiver)
}

fn save_output_chunk(
    save_output: &Option<Arc<Mutex<std::fs::File>>>,
    chunk: &[u8],
) -> std::io::Result<()> {
    if let Some(save_output) = save_output {
        let mut save_output = save_output
            .lock()
            .map_err(|_| std::io::Error::other("saved output file lock was poisoned"))?;

        save_output.write_all(chunk)?;
        save_output.flush()?;
    }

    Ok(())
}

fn to_exec_bg_result(stdout: Vec<u8>, stderr: Vec<u8>) -> (Option<String>, Option<String>) {
    (
        Some(String::from_utf8(stdout).unwrap_or_default()),
        Some(String::from_utf8(stderr).unwrap_or_default()),
    )
}

pub fn exec_bg(
    ctx: Rc<RefCell<LibContext>>,
) -> impl Fn(&Lua, (String, Option<LuaTable>)) -> LuaResult<LuaTable> {
    move |lua, (command, options)| {
        if ctx.borrow().verbose_print_enabled {
            eprintln!("Executing command: {}", command)
        }

        let options = options
            .map(|options| {
                Ok::<ExecBgOptions, LuaError>(ExecBgOptions {
                    wait: options.get("wait").ok(),
                    save_output_as: options.get("save_output_as").ok(),
                    env: parse_env_option(&options)?,
                })
            })
            .transpose()?
            .unwrap_or(ExecBgOptions {
                wait: None,
                save_output_as: None,
                env: HashMap::new(),
            });

        let save_output = match options.save_output_as {
            Some(path) => Some(Arc::new(Mutex::new(std::fs::File::create(path)?))),
            None => None,
        };

        let mut process = crate::common::spawn_background_process(&command, Some(&options.env))?;

        let result: Result<(Option<String>, Option<String>), LuaError> = if let Some(wait) =
            options.wait
        {
            match wait_process_until(&mut process, save_output, |stdout, stderr| {
                let stdout_str = String::from_utf8_lossy(stdout).to_string();
                let stderr_str = String::from_utf8_lossy(stderr).to_string();

                wait.call::<bool>((stdout_str, stderr_str))
            }) {
                Err(WaitProcessError::IoError(err)) => Err(LuaError::RuntimeError(err.to_string())),
                Err(WaitProcessError::LuaError(err)) => Err(err),
                Err(WaitProcessError::TimedOut { stdout, stderr }) => {
                    Err(LuaError::RuntimeError(format!(
                        "Timed out: stdout: {}; stderr: {}",
                        String::from_utf8_lossy(&stdout),
                        String::from_utf8_lossy(&stderr)
                    )))
                }
                Ok((stdout, stderr)) => Ok((stdout, stderr)),
            }
        } else {
            start_process_output_readers(&mut process, save_output);
            Ok((None, None))
        };

        ctx.borrow_mut().process_list.push_back(process);

        let (stdout, stderr) = match result {
            Err(err) => return Err(err),
            Ok((stdout, stderr)) => (stdout.unwrap_or_default(), stderr.unwrap_or_default()),
        };

        let result_lua = lua.create_table().unwrap();
        result_lua.set("stdout", stdout).unwrap();
        result_lua.set("stderr", stderr).unwrap();

        LuaResult::Ok(result_lua)
    }
}

struct ExecResult {
    stdout: Option<String>,
    stderr: Option<String>,
    error: Option<String>,
    status: Option<i32>,
}

struct ExecOptions {
    stdin: Option<String>,
    env: HashMap<String, String>,
}

pub fn exec(
    ctx: Rc<RefCell<LibContext>>,
) -> impl Fn(&Lua, (String, Option<LuaTable>)) -> LuaResult<LuaTable> {
    move |lua, (command, options)| {
        if ctx.borrow().verbose_print_enabled {
            eprintln!("Executing command: {}", command);
        }

        let options = options
            .map(|options| {
                Ok::<ExecOptions, LuaError>(ExecOptions {
                    stdin: options.get("stdin").ok(),
                    env: parse_env_option(&options)?,
                })
            })
            .transpose()?
            .unwrap_or(ExecOptions {
                stdin: None,
                env: HashMap::new(),
            });

        let mut command_builder = std::process::Command::new("/bin/sh");
        command_builder.arg("-c").arg(command);
        command_builder.envs(options.env);

        if options.stdin.is_some() {
            command_builder.stdin(std::process::Stdio::piped());
        }

        let result = match command_builder.output_with_stdin(options.stdin) {
            Err(err) => ExecResult {
                stdout: Some("".to_string()),
                stderr: Some("".to_string()),
                error: Some(err.to_string()),
                status: None,
            },
            Ok(result) => ExecResult {
                stdout: Some(
                    String::from_utf8(result.stdout)
                        .unwrap_or_default()
                        .trim_end()
                        .to_string(),
                ),
                stderr: Some(
                    String::from_utf8(result.stderr)
                        .unwrap_or_default()
                        .trim_end()
                        .to_string(),
                ),
                error: None,
                status: result.status.code(),
            },
        };

        let result_lua = lua.create_table().unwrap();
        result_lua
            .set("stdout", result.stdout.unwrap_or_default())
            .unwrap();
        result_lua
            .set("stderr", result.stderr.unwrap_or_default())
            .unwrap();
        result_lua
            .set(
                "error",
                result.error.map(|err| lua.create_string(err).unwrap()),
            )
            .unwrap();
        result_lua.set("status", result.status).unwrap();

        LuaResult::Ok(result_lua)
    }
}

pub fn exec_wrap(
    ctx: Rc<RefCell<LibContext>>,
) -> impl Fn(&Lua, LuaTable) -> LuaResult<LuaFunction> {
    move |lua, options| {
        let command = options.get::<LuaValue>("command")?;
        if !matches!(command, LuaValue::String(_) | LuaValue::Function(_)) {
            return Err(LuaError::RuntimeError(
                "exec_wrap command must be a string or a function".to_string(),
            ));
        }

        let stdin = options.get::<LuaValue>("stdin")?;
        if !matches!(
            stdin,
            LuaValue::Nil | LuaValue::String(_) | LuaValue::Function(_)
        ) {
            return Err(LuaError::RuntimeError(
                "exec_wrap stdin must be a string, a function, or nil".to_string(),
            ));
        }

        let output = match options.get::<LuaValue>("output")? {
            LuaValue::Nil => None,
            LuaValue::Function(output) => Some(output),
            _ => {
                return Err(LuaError::RuntimeError(
                    "exec_wrap output must be a function or nil".to_string(),
                ));
            }
        };

        let run = exec(ctx.clone());
        lua.create_function(move |lua, arg: LuaValue| {
            let LuaValue::String(command) = resolve_exec_wrap_input(&command, arg.clone())? else {
                return Err(LuaError::RuntimeError(
                    "exec_wrap command callback must return a string".to_string(),
                ));
            };
            let command = command.to_str()?.to_string();

            let options = match resolve_exec_wrap_input(&stdin, arg)? {
                LuaValue::Nil => None,
                LuaValue::String(stdin) => {
                    stdin.to_str()?;
                    let options = lua.create_table()?;
                    options.set("stdin", stdin)?;
                    Some(options)
                }
                _ => {
                    return Err(LuaError::RuntimeError(
                        "exec_wrap stdin callback must return a string or nil".to_string(),
                    ));
                }
            };

            let result = run(lua, (command, options))?;
            match &output {
                Some(output) => output.call::<LuaMultiValue>(result),
                None => result.into_lua_multi(lua),
            }
        })
    }
}

fn resolve_exec_wrap_input(value: &LuaValue, arg: LuaValue) -> LuaResult<LuaValue> {
    match value {
        LuaValue::Function(callback) => callback.call(arg),
        value => Ok(value.clone()),
    }
}

fn parse_env_option(options: &LuaTable) -> LuaResult<HashMap<String, String>> {
    let env_value: LuaValue = options.get("env")?;

    let env_table = match env_value {
        LuaValue::Nil => return Ok(HashMap::new()),
        LuaValue::Table(table) => table,
        _ => {
            return Err(LuaError::RuntimeError(
                "env must be a table of string keys and string values".to_string(),
            ));
        }
    };

    let mut env = HashMap::new();

    for pair in env_table.pairs::<LuaValue, LuaValue>() {
        let (key, value) = pair?;

        let LuaValue::String(key) = key else {
            return Err(LuaError::RuntimeError(
                "env keys must be strings".to_string(),
            ));
        };

        let LuaValue::String(value) = value else {
            return Err(LuaError::RuntimeError(
                "env values must be strings".to_string(),
            ));
        };

        env.insert(key.to_str()?.to_string(), value.to_str()?.to_string());
    }

    Ok(env)
}

trait OutputWithStdin {
    fn output_with_stdin(&mut self, stdin: Option<String>)
    -> std::io::Result<std::process::Output>;
}

impl OutputWithStdin for std::process::Command {
    fn output_with_stdin(
        &mut self,
        stdin: Option<String>,
    ) -> std::io::Result<std::process::Output> {
        if let Some(stdin) = stdin {
            self.stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());

            let mut child = self.spawn()?;
            let stdin_writer = child.stdin.take().map(|mut child_stdin| {
                std::thread::spawn(move || match child_stdin.write_all(stdin.as_bytes()) {
                    Ok(_) => Ok(()),
                    Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
                    Err(err) => Err(err),
                })
            });

            let output = child.wait_with_output()?;

            if let Some(stdin_writer) = stdin_writer {
                match stdin_writer.join() {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => return Err(err),
                    Err(_) => return Err(std::io::Error::other("stdin writer thread panicked")),
                }
            }

            Ok(output)
        } else {
            self.output()
        }
    }
}

fn test_match(filter: &FilterMode, test_name: &str) -> bool {
    match filter {
        FilterMode::Exact(value) => value.to_lowercase() == test_name.to_lowercase(),
        FilterMode::Regex(value) => {
            if let Ok(r) = regex::Regex::new(&value) {
                r.is_match(test_name)
            } else {
                false
            }
        }
    }
}

const CHILD_TEST_FAILED: &str = "__testbox_child_test_failed__";

fn lua_runtime_error(err: &LuaError) -> Option<String> {
    match err {
        LuaError::CallbackError {
            cause,
            traceback: _,
        } => {
            if let LuaError::RuntimeError(err) = cause.as_ref() {
                Some(err.to_owned())
            } else {
                None
            }
        }
        LuaError::RuntimeError(err) => Some(err.to_owned()),
        _ => None,
    }
}

fn is_child_test_failure(err: &LuaError) -> bool {
    lua_runtime_error(err).as_deref() == Some(CHILD_TEST_FAILED)
}

fn lua_error_message(err: LuaError) -> String {
    match err.clone() {
        LuaError::CallbackError {
            cause,
            traceback: _,
        } => {
            if let LuaError::RuntimeError(err) = cause.as_ref() {
                err.to_owned()
            } else {
                err.to_string()
            }
        }
        _ => err.to_string(),
    }
}

fn print_test_start(test_name: &str, depth: usize) {
    println!("{}⌛ {}", "  ".repeat(depth), test_name);
    flush_stdout();
}

fn test_output(test_name: &str, depth: usize, failed: bool, errors: Vec<String>) -> String {
    let indent = "  ".repeat(depth);
    let mut output = String::new();

    output.push_str(&indent);
    output.push_str(if failed { "❌ " } else { "✅ " });
    output.push_str(test_name);
    output.push('\n');

    for err in errors {
        for line in err.lines() {
            output.push_str(&indent);
            output.push_str(line);
            output.push('\n');
        }
    }

    output
}

pub fn testbox_module(lua: &Lua, ctx: Rc<RefCell<LibContext>>) -> LuaResult<LuaTable> {
    let testbox = lua.create_table()?;
    testbox.set(
        "after_each",
        lua.create_function(move |_, hook: LuaFunction| {
            ctx.borrow_mut().after_each_hooks.push(hook);
            Ok(())
        })?,
    )?;
    Ok(testbox)
}

fn run_after_each(
    lua: &Lua,
    ctx: &RefCell<LibContext>,
    test_name: &str,
    body_passed: bool,
) -> Vec<String> {
    let (hooks, path, passed) = {
        let mut ctx = ctx.borrow_mut();
        if ctx.after_each_hooks.is_empty() {
            return Vec::new();
        }

        let path: Vec<_> = ctx
            .test_frames
            .iter()
            .map(|frame| frame.test_name.clone())
            .collect();
        let frame = ctx.test_frames.last().expect("test frame should exist");
        let passed = body_passed && !frame.failed;
        ctx.running_after_each = true;
        (ctx.after_each_hooks.clone(), path, passed)
    };

    let mut errors = Vec::new();
    for (index, hook) in hooks.iter().enumerate() {
        let result = (|| {
            let test_case = lua.create_table()?;
            test_case.set("name", test_name)?;
            test_case.set(
                "path",
                lua.create_sequence_from(path.iter().map(String::as_str))?,
            )?;
            test_case.set("passed", passed)?;
            hook.call::<()>(test_case)
        })();

        if let Err(err) = result {
            errors.push(format!(
                "after_each hook {} failed:\n{}",
                index + 1,
                lua_error_message(err)
            ));
        }
    }
    ctx.borrow_mut().running_after_each = false;
    errors
}

pub fn test(ctx: Rc<RefCell<LibContext>>) -> impl Fn(&Lua, (String, LuaFunction)) -> LuaResult<()> {
    move |lua, (test_name, func)| {
        {
            let ctx = ctx.borrow();
            if ctx.running_after_each {
                return Err(LuaError::RuntimeError(
                    "test() cannot be called from an after_each hook".to_owned(),
                ));
            }
            if ctx.stop_requested {
                return Ok(());
            }
            if let Some(test_filter) = &ctx.test_filter
                && !test_match(test_filter, &test_name)
            {
                return Ok(());
            }
        }

        let depth = {
            let mut ctx = ctx.borrow_mut();
            ctx.print_test_file_header();

            if let Some(parent) = ctx.test_frames.last_mut() {
                if !parent.started {
                    print_test_start(&parent.test_name, parent.depth);
                    parent.started = true;
                }
            }

            let depth = ctx.test_frames.len();
            let process_start = ctx.process_list.len();
            ctx.test_frames.push(TestFrame {
                test_name: test_name.clone(),
                depth,
                started: false,
                failed: false,
                process_start,
            });

            depth
        };

        let result = func.call::<()>(());
        let body_error = match result {
            Ok(()) => None,
            Err(err) if is_child_test_failure(&err) => None,
            Err(err) => Some(lua_error_message(err)),
        };
        let hook_errors = run_after_each(lua, &ctx, &test_name, body_error.is_none());
        let errors: Vec<_> = body_error.into_iter().chain(hook_errors).collect();

        let mut top_level_output = None;
        let mut should_propagate = false;
        let should_abort;

        {
            let mut ctx = ctx.borrow_mut();
            let frame = ctx.test_frames.pop().expect("test frame should exist");
            let failed = frame.failed || !errors.is_empty();
            let output = test_output(&test_name, depth, failed, errors);
            let verbose = ctx.verbose_print_enabled;

            crate::common::kill_processes_from(&mut ctx.process_list, frame.process_start, verbose);

            if failed {
                ctx.has_failed = true;
                if ctx.fail_fast {
                    ctx.stop_requested = true;
                }
            }

            if let Some(parent) = ctx.test_frames.last_mut() {
                if failed {
                    parent.failed = true;
                    should_propagate = true;
                }
                print!("{}", output);
                flush_stdout();
            } else {
                top_level_output = Some(output);
            }

            should_abort = ctx.stop_requested;
        }

        if let Some(output) = top_level_output {
            print!("{}", output);
            flush_stdout();
        }

        if should_abort || should_propagate {
            return Err(LuaError::RuntimeError(CHILD_TEST_FAILED.to_string()));
        }

        Ok(())
    }
}

pub fn fetch(_ctx: Rc<RefCell<LibContext>>) -> impl Fn(&Lua, LuaValue) -> LuaResult<LuaTable> {
    move |lua, value| {
        let options = serde_json::to_value(value)
            .unwrap()
            .as_object()
            .ok_or(LuaError::RuntimeError("Invalid fetch options.".to_string()))?
            .clone();

        let fetch_options = FetchOptions {
            url: options
                .get("url")
                .ok_or(LuaError::RuntimeError("Missing URL".to_string()))?
                .as_str()
                .ok_or(LuaError::RuntimeError(
                    "Wrong format for URL field".to_string(),
                ))?
                .to_string(),
            method: reqwest::Method::try_from(
                options
                    .get("method")
                    .unwrap_or(&Value::String("get".to_string()))
                    .as_str()
                    .ok_or(LuaError::RuntimeError(
                        "Failed to decode method".to_string(),
                    ))?
                    .to_uppercase()
                    .as_str(),
            )
            .unwrap(),
            body: if let Some(body) = options.get("body") {
                Some(
                    body.as_str()
                        .ok_or(LuaError::RuntimeError("Body must be string".to_string()))?
                        .to_string(),
                )
            } else {
                None
            },
            headers: if let Some(headers) = options.get("headers") {
                if let Some(headers) = headers.as_object() {
                    let mut hm = HeaderMap::new();
                    for (key, value) in headers {
                        let value = value.as_str();
                        if value.is_none() {
                            continue;
                        }

                        hm.insert(
                            reqwest::header::HeaderName::from_bytes(key.as_bytes()).unwrap(),
                            reqwest::header::HeaderValue::from_str(value.unwrap()).unwrap(),
                        );
                    }

                    Some(hm)
                } else {
                    None
                }
            } else {
                None
            },
        };

        let mut request = reqwest::blocking::Request::new(
            fetch_options.method,
            url::Url::parse(&fetch_options.url).unwrap(),
        );

        if let Some(body) = fetch_options.body {
            let body_set = request.body_mut();
            *body_set = Some(reqwest::blocking::Body::from(body));
        }

        if let Some(headers) = fetch_options.headers {
            *request.headers_mut() = headers;
        }

        let response = reqwest::blocking::Client::new().execute(request).unwrap();

        let lua_response = lua.create_table()?;
        lua_response.set("status", response.status().as_u16())?;
        lua_response.set("headers", {
            let headers = lua.create_table().unwrap();
            for (key, value) in response.headers().iter() {
                headers
                    .set(key.as_str().to_string(), value.to_str().unwrap())
                    .unwrap();
            }

            headers
        })?;

        let response_body = response.text().unwrap_or_default();

        lua_response.set("body", response_body.clone())?;
        lua_response.set(
            "json",
            lua.to_value(match &serde_json::from_str::<Value>(&response_body).ok() {
                Some(json) => json,
                _ => &Value::Null,
            })
            .unwrap(),
        )?;

        Ok(lua_response)
    }
}

pub fn expect_equal(
    _ctx: Rc<RefCell<LibContext>>,
) -> impl Fn(&Lua, LuaMultiValue) -> LuaResult<()> {
    move |_lua, values| {
        if values.len() != 2 {
            return Err(LuaError::BindError);
        }

        let values = values
            .iter()
            .map(|value| serde_json::to_value(value).unwrap())
            .collect::<Vec<Value>>();

        let [a, b]: [Value; 2] = values.try_into().unwrap();

        if !a.eq(&b) {
            return Err(LuaError::RuntimeError(format!(
                "Not equal!\nLeft:  {}\nRight: {}",
                a, b,
            )));
        }

        Ok(())
    }
}

pub fn expect_match(
    _ctx: Rc<RefCell<LibContext>>,
) -> impl Fn(&Lua, LuaMultiValue) -> LuaResult<()> {
    move |_lua, values| {
        if values.len() != 2 {
            return Err(LuaError::BindError);
        }

        let values = values.into_iter().collect::<Vec<LuaValue>>();
        let [actual_lua, expected_lua]: [LuaValue; 2] = values.try_into().unwrap();

        if !matches!(actual_lua, LuaValue::Table(_)) || !matches!(expected_lua, LuaValue::Table(_))
        {
            return Err(LuaError::RuntimeError(
                "expect_match expects two tables".to_string(),
            ));
        }

        let actual = serde_json::to_value(actual_lua).unwrap();
        let expected = serde_json::to_value(expected_lua).unwrap();

        if let Some(message) = match_partial_value(&actual, &expected, "$") {
            return Err(LuaError::RuntimeError(format!(
                "Not matching!\n{}",
                message
            )));
        }

        Ok(())
    }
}

fn match_partial_value(actual: &Value, expected: &Value, path: &str) -> Option<String> {
    match expected {
        Value::Object(expected_object) => {
            let Value::Object(actual_object) = actual else {
                return Some(format!(
                    "At:    {}\nLeft:  {}\nRight: {}",
                    path, actual, expected
                ));
            };

            for (key, expected_value) in expected_object {
                let key_path = format!("{}.{}", path, key);
                let Some(actual_value) = actual_object.get(key) else {
                    return Some(format!(
                        "Missing key: {}\nRight:       {}",
                        key_path, expected_value
                    ));
                };

                if let Some(message) = match_partial_value(actual_value, expected_value, &key_path)
                {
                    return Some(message);
                }
            }

            None
        }
        _ if actual.eq(expected) => None,
        _ => Some(format!(
            "At:    {}\nLeft:  {}\nRight: {}",
            path, actual, expected
        )),
    }
}

pub fn json_encode(_ctx: Rc<RefCell<LibContext>>) -> impl Fn(&Lua, LuaValue) -> LuaResult<String> {
    move |lua, value| {
        let value = normalize_json_encode_value(lua, value, &mut HashSet::new())?;
        let json_value: serde_json::Value = lua.from_value(value)?;

        Ok(serde_json::to_string(&json_value).unwrap())
    }
}

fn normalize_json_encode_value(
    lua: &Lua,
    value: LuaValue,
    visited_tables: &mut HashSet<*const c_void>,
) -> LuaResult<LuaValue> {
    match value {
        LuaValue::LightUserData(value) if value == empty_array_marker() => {
            let table = lua.create_table()?;
            table.set_metatable(Some(lua.array_metatable()))?;

            Ok(LuaValue::Table(table))
        }
        LuaValue::Table(table) => normalize_json_encode_table(lua, table, visited_tables),
        value => Ok(value),
    }
}

fn normalize_json_encode_table(
    lua: &Lua,
    table: LuaTable,
    visited_tables: &mut HashSet<*const c_void>,
) -> LuaResult<LuaValue> {
    let table_pointer = table.to_pointer();
    if !visited_tables.insert(table_pointer) {
        return Err(LuaError::RuntimeError(
            "recursive tables cannot be json encoded".to_string(),
        ));
    }

    let normalized_table = lua.create_table()?;
    if has_array_metatable(lua, &table) {
        normalized_table.set_metatable(Some(lua.array_metatable()))?;
    }

    for pair in table.pairs::<LuaValue, LuaValue>() {
        let (key, value) = pair?;
        normalized_table.set(
            key,
            normalize_json_encode_value(lua, value, visited_tables)?,
        )?;
    }

    visited_tables.remove(&table_pointer);

    Ok(LuaValue::Table(normalized_table))
}

fn has_array_metatable(lua: &Lua, table: &LuaTable) -> bool {
    table
        .metatable()
        .is_some_and(|metatable| metatable.to_pointer() == lua.array_metatable().to_pointer())
}

pub fn json_decode(_ctx: Rc<RefCell<LibContext>>) -> impl Fn(&Lua, String) -> LuaResult<LuaValue> {
    move |lua, value| {
        let json_decoded: serde_json::Value = serde_json::from_str(&value).unwrap();

        Ok(lua.to_value(&json_decoded)?)
    }
}

pub fn random_chars(_ctx: Rc<RefCell<LibContext>>) -> impl Fn(&Lua, i32) -> LuaResult<String> {
    move |_lua, len| Ok(get_rand_chars(len as usize))
}

pub fn merge_table(
    _ctx: Rc<RefCell<LibContext>>,
) -> impl Fn(&Lua, LuaMultiValue) -> LuaResult<LuaTable> {
    move |lua, values| {
        let merged = lua.create_table()?;

        for value in values {
            let table = match value {
                LuaValue::Table(table) => table,
                value => {
                    return Err(LuaError::RuntimeError(format!(
                        "merge expects tables, got {}",
                        value.type_name()
                    )));
                }
            };

            for pair in table.pairs::<LuaValue, LuaValue>() {
                let (key, value) = pair?;
                merged.raw_set(key, value)?;
            }
        }

        Ok(merged)
    }
}

pub fn interpolate(
    _ctx: Rc<RefCell<LibContext>>,
) -> impl Fn(&Lua, (String, LuaTable)) -> LuaResult<String> {
    move |lua, (input, variables)| {
        let tostring: LuaFunction = lua.globals().get("tostring")?;
        let mut output = String::with_capacity(input.len());
        let mut remaining = input.as_str();

        while let Some(open_brace) = remaining.find('{') {
            output.push_str(&remaining[..open_brace]);
            let after_open_brace = &remaining[open_brace + 1..];
            let Some(close_brace) = after_open_brace.find('}') else {
                output.push_str(&remaining[open_brace..]);
                remaining = "";
                break;
            };

            let key = &after_open_brace[..close_brace];
            let value = variables.get::<LuaValue>(key)?;
            if value.is_nil() {
                output.push('{');
                output.push_str(key);
                output.push('}');
            } else {
                output.push_str(&tostring.call::<String>(value)?);
            }

            remaining = &after_open_brace[close_brace + 1..];
        }

        output.push_str(remaining);
        Ok(output)
    }
}

pub fn copy_table(_ctx: Rc<RefCell<LibContext>>) -> impl Fn(&Lua, LuaTable) -> LuaResult<LuaTable> {
    move |lua, value| {
        let mut visited = HashMap::new();
        copy_lua_table(lua, value, &mut visited)
    }
}

const ERR_FILE_DOES_NOT_EXIST: &str = "ERR_FILE_DOES_NOT_EXIST";
const ERR_NOT_A_FILE: &str = "ERR_NOT_A_FILE";
const ERR_DIR_DOES_NOT_EXIST: &str = "ERR_DIR_DOES_NOT_EXIST";
const ERR_NOT_A_DIR: &str = "ERR_NOT_A_DIR";
const ERR_INVALID_SORT_OPTION: &str = "ERR_INVALID_SORT_OPTION";
const ERR_SYMLINK_NOT_SUPPORTED: &str = "ERR_SYMLINK_NOT_SUPPORTED";

pub fn fs_module(lua: &Lua) -> LuaResult<LuaTable> {
    let fs = lua.create_table()?;
    let wrap_function: LuaFunction = lua
        .load(
            r#"
            return function(native_function)
                return function(...)
                    local ok, result = pcall(native_function, ...)
                    if not ok then
                        local message = tostring(result)
                        local runtime_message = message:match("^runtime error: ([^\n]+)")
                        error(runtime_message or message, 0)
                    end
                    return result
                end
            end
            "#,
        )
        .eval()?;

    fs.set(
        "read_to_string",
        wrap_function.call::<LuaFunction>(lua.create_function(fs_read_to_string)?)?,
    )?;
    fs.set(
        "read_dir",
        wrap_function.call::<LuaFunction>(lua.create_function(fs_read_dir)?)?,
    )?;
    fs.set(
        "create_file",
        wrap_function.call::<LuaFunction>(lua.create_function(fs_create_file)?)?,
    )?;
    fs.set(
        "create_dir",
        wrap_function.call::<LuaFunction>(lua.create_function(fs_create_dir)?)?,
    )?;
    Ok(fs)
}

fn fs_read_to_string(_: &Lua, path: String) -> LuaResult<String> {
    reject_symlink_components(Path::new(&path))?;

    let metadata = match std::fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(fs_error(ERR_FILE_DOES_NOT_EXIST));
        }
        Err(err) => return Err(fs_io_error(err)),
    };

    if !metadata.is_file() {
        return Err(fs_error(ERR_NOT_A_FILE));
    }

    std::fs::read_to_string(path).map_err(fs_io_error)
}

#[derive(Clone, Copy)]
enum ReadDirSort {
    Alphabetic,
    Numeric,
}

fn fs_read_dir(lua: &Lua, (path, options): (String, Option<LuaTable>)) -> LuaResult<LuaTable> {
    let sort = match options
        .map(|options| options.get::<Option<String>>("sort"))
        .transpose()?
    {
        None | Some(None) => ReadDirSort::Alphabetic,
        Some(Some(sort)) if sort == "alphabetic" => ReadDirSort::Alphabetic,
        Some(Some(sort)) if sort == "numeric" => ReadDirSort::Numeric,
        Some(Some(_)) => return Err(fs_error(ERR_INVALID_SORT_OPTION)),
    };

    reject_symlink_components(Path::new(&path))?;
    let metadata = match std::fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(fs_error(ERR_DIR_DOES_NOT_EXIST));
        }
        Err(err) => return Err(fs_io_error(err)),
    };

    if !metadata.is_dir() {
        return Err(fs_error(ERR_NOT_A_DIR));
    }

    let mut entries = std::fs::read_dir(&path)
        .map_err(fs_io_error)?
        .map(|entry| {
            let entry = entry.map_err(fs_io_error)?;
            let file_type = entry.file_type().map_err(fs_io_error)?;
            if file_type.is_symlink() {
                return Err(fs_error(ERR_SYMLINK_NOT_SUPPORTED));
            }

            let name = entry.file_name().into_string().map_err(|_| {
                LuaError::RuntimeError("directory entry name is not valid UTF-8".to_string())
            })?;
            let kind = if file_type.is_dir() {
                "directory"
            } else {
                "file"
            };
            Ok((name, kind))
        })
        .collect::<LuaResult<Vec<_>>>()?;

    entries.sort_by(|(name_a, _), (name_b, _)| match sort {
        ReadDirSort::Alphabetic => name_a.cmp(name_b),
        ReadDirSort::Numeric => natural_cmp(name_a, name_b),
    });

    let result = lua.create_table()?;
    for (index, (name, kind)) in entries.into_iter().enumerate() {
        let entry = lua.create_table()?;
        entry.set("kind", kind)?;
        entry.set("name", name)?;
        result.set(index + 1, entry)?;
    }
    Ok(result)
}

fn fs_create_file(_: &Lua, (path, data): (String, Option<String>)) -> LuaResult<()> {
    reject_symlink_components(Path::new(&path))?;

    match std::fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(fs_error(ERR_SYMLINK_NOT_SUPPORTED));
            }
            return if metadata.is_file() {
                Ok(())
            } else {
                Err(fs_error(ERR_NOT_A_FILE))
            };
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(fs_io_error(err)),
    }

    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut file) => {
            if let Some(data) = data {
                file.write_all(data.as_bytes()).map_err(fs_io_error)?;
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Err(fs_error(ERR_DIR_DOES_NOT_EXIST))
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            let metadata = std::fs::symlink_metadata(&path).map_err(fs_io_error)?;
            if metadata.file_type().is_symlink() {
                Err(fs_error(ERR_SYMLINK_NOT_SUPPORTED))
            } else if metadata.is_file() {
                Ok(())
            } else {
                Err(fs_error(ERR_NOT_A_FILE))
            }
        }
        Err(err) => Err(fs_io_error(err)),
    }
}

struct CreateDirOptions {
    create_parents: bool,
}

fn fs_create_dir(_: &Lua, (path, options): (String, Option<LuaTable>)) -> LuaResult<()> {
    let options = options
        .map(|options| {
            Ok::<CreateDirOptions, LuaError>(CreateDirOptions {
                create_parents: options
                    .get::<Option<bool>>("create_parents")?
                    .unwrap_or(false),
            })
        })
        .transpose()?
        .unwrap_or(CreateDirOptions {
            create_parents: false,
        });

    reject_symlink_components(Path::new(&path))?;
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(fs_error(ERR_SYMLINK_NOT_SUPPORTED));
            }
            return if metadata.is_dir() {
                Ok(())
            } else {
                Err(fs_error(ERR_NOT_A_DIR))
            };
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(fs_io_error(err)),
    }

    let result = if options.create_parents {
        std::fs::create_dir_all(&path)
    } else {
        std::fs::create_dir(&path)
    };

    match result {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Err(fs_error(ERR_DIR_DOES_NOT_EXIST))
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            let metadata = std::fs::symlink_metadata(&path).map_err(fs_io_error)?;
            if metadata.file_type().is_symlink() {
                Err(fs_error(ERR_SYMLINK_NOT_SUPPORTED))
            } else if metadata.is_dir() {
                Ok(())
            } else {
                Err(fs_error(ERR_NOT_A_DIR))
            }
        }
        Err(err) => Err(fs_io_error(err)),
    }
}

fn reject_symlink_components(path: &Path) -> LuaResult<()> {
    let mut current = PathBuf::new();
    let components = path.components().collect::<Vec<_>>();
    let last_normal = components
        .iter()
        .rposition(|component| matches!(component, Component::Normal(_)));

    for (index, component) in components.iter().enumerate() {
        match component {
            Component::Prefix(_) | Component::RootDir => current.push(component.as_os_str()),
            Component::CurDir => continue,
            Component::ParentDir => current.push(component.as_os_str()),
            Component::Normal(name) => current.push(name),
        }

        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(fs_error(ERR_SYMLINK_NOT_SUPPORTED));
            }
            Ok(metadata)
                if !metadata.is_dir()
                    && last_normal.is_some_and(|last_normal| index < last_normal) =>
            {
                return Err(fs_error(ERR_NOT_A_DIR));
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
            Err(err) => return Err(fs_io_error(err)),
        }
    }
    Ok(())
}

fn fs_error(message: &str) -> LuaError {
    LuaError::RuntimeError(message.to_string())
}

fn fs_io_error(err: std::io::Error) -> LuaError {
    LuaError::RuntimeError(err.to_string())
}

fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;

    let mut a_rest = a;
    let mut b_rest = b;
    while !a_rest.is_empty() && !b_rest.is_empty() {
        let a_first = a_rest.chars().next().unwrap();
        let b_first = b_rest.chars().next().unwrap();
        let a_is_digit = a_first.is_ascii_digit();
        let b_is_digit = b_first.is_ascii_digit();

        if a_is_digit && b_is_digit {
            let a_len = a_rest.bytes().take_while(u8::is_ascii_digit).count();
            let b_len = b_rest.bytes().take_while(u8::is_ascii_digit).count();
            let a_digits = &a_rest[..a_len];
            let b_digits = &b_rest[..b_len];
            let a_significant = a_digits.trim_start_matches('0');
            let b_significant = b_digits.trim_start_matches('0');
            let ordering = a_significant
                .len()
                .cmp(&b_significant.len())
                .then_with(|| a_significant.cmp(b_significant))
                .then_with(|| a_digits.len().cmp(&b_digits.len()));
            if ordering != Ordering::Equal {
                return ordering;
            }
            a_rest = &a_rest[a_len..];
            b_rest = &b_rest[b_len..];
        } else {
            let ordering = a_first.cmp(&b_first);
            if ordering != Ordering::Equal {
                return ordering;
            }
            a_rest = &a_rest[a_first.len_utf8()..];
            b_rest = &b_rest[b_first.len_utf8()..];
        }
    }
    a_rest.len().cmp(&b_rest.len())
}

fn copy_lua_table(
    lua: &Lua,
    table: LuaTable,
    visited: &mut HashMap<*const c_void, LuaTable>,
) -> LuaResult<LuaTable> {
    let table_ptr = table.to_pointer();
    if let Some(copied) = visited.get(&table_ptr) {
        return Ok(copied.clone());
    }

    let copied = lua.create_table()?;
    visited.insert(table_ptr, copied.clone());

    for pair in table.pairs::<LuaValue, LuaValue>() {
        let (key, value) = pair?;
        copied.raw_set(
            copy_lua_value(lua, key, visited)?,
            copy_lua_value(lua, value, visited)?,
        )?;
    }

    if let Some(metatable) = table.metatable() {
        copied.set_metatable(Some(copy_lua_table(lua, metatable, visited)?))?;
    }

    Ok(copied)
}

fn copy_lua_value(
    lua: &Lua,
    value: LuaValue,
    visited: &mut HashMap<*const c_void, LuaTable>,
) -> LuaResult<LuaValue> {
    match value {
        LuaValue::Table(table) => Ok(LuaValue::Table(copy_lua_table(lua, table, visited)?)),
        value => Ok(value),
    }
}

pub fn get_rand_chars(len: usize) -> String {
    let mut rng = rand::rng();
    Alphanumeric.sample_string(&mut rng, len)
}
