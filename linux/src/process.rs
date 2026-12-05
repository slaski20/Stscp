// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Running subprocesses without a shell (port of `ProcessRunner` in `SSHSession.swift`).

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

pub type Env = HashMap<String, String>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl ProcessResult {
    #[cfg(test)]
    pub fn new(exit_code: i32, stdout: &str, stderr: &str) -> Self {
        Self { exit_code, stdout: stdout.into(), stderr: stderr.into() }
    }
}

/// One side of a two-process pipeline (`producer | consumer`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipelineStage {
    pub executable: String,
    pub arguments: Vec<String>,
}

/// An already unlinked file in the temp directory. Output goes to such files instead of pipes:
/// a background `ssh -M` master inherits its launcher's stdout/stderr, so waiting for pipe EOF
/// would hang until the master exits.
fn anonymous_file() -> io::Result<File> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir();
    loop {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("stscp-out-{}-{n}", std::process::id()));
        match OpenOptions::new().read(true).write(true).create_new(true).open(&path) {
            Ok(file) => {
                std::fs::remove_file(&path)?;
                return Ok(file);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

fn read_all(file: &mut File) -> String {
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(0)).is_ok() {
        let _ = file.read_to_end(&mut bytes);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn code(status: ExitStatus) -> i32 {
    status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

pub fn run(executable: &str, arguments: &[String], env: &Env) -> io::Result<ProcessResult> {
    let mut out = anonymous_file()?;
    let mut err = anonymous_file()?;
    let status = Command::new(executable)
        .args(arguments)
        .envs(env)
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(err.try_clone()?)
        .status()?;
    Ok(ProcessResult { exit_code: code(status), stdout: read_all(&mut out), stderr: read_all(&mut err) })
}

/// Runs `producer | consumer` without a shell, so no argument is ever re-parsed, and reports
/// both exit statuses (a shell pipeline would hide the producer's failure).
#[cfg(test)]
pub fn run_pipeline(
    producer: &PipelineStage,
    consumer: &PipelineStage,
    env: &Env,
) -> io::Result<(ProcessResult, ProcessResult)> {
    run_pipeline_envs(producer, env, consumer, env)
}

/// Like `run_pipeline`, with an environment per stage: a server-to-server copy runs two ssh
/// clients, and one server's password must never reach the other one.
pub fn run_pipeline_envs(
    producer: &PipelineStage,
    producer_env: &Env,
    consumer: &PipelineStage,
    consumer_env: &Env,
) -> io::Result<(ProcessResult, ProcessResult)> {
    let mut first_err = anonymous_file()?;
    let mut second_out = anonymous_file()?;
    let mut second_err = anonymous_file()?;
    let mut second = Command::new(&consumer.executable)
        .args(&consumer.arguments)
        .envs(consumer_env)
        .stdin(Stdio::piped())
        .stdout(second_out.try_clone()?)
        .stderr(second_err.try_clone()?)
        .spawn()?;
    let link = second.stdin.take().expect("piped stdin");
    // The command is dropped right after spawning, closing this process's copy of the pipe,
    // so the consumer sees EOF when the producer exits (or fails to start).
    let first = {
        let mut command = Command::new(&producer.executable);
        command.args(&producer.arguments).envs(producer_env).stdin(Stdio::null()).stdout(Stdio::from(link));
        match first_err.try_clone() {
            Ok(file) => command.stderr(file),
            Err(e) => return Err(e),
        };
        command.spawn()
    };
    let first_result = match first {
        Ok(mut child) => {
            let status = child.wait()?;
            ProcessResult { exit_code: code(status), stdout: String::new(), stderr: read_all(&mut first_err) }
        }
        Err(error) => {
            // The consumer is already waiting for input: end it instead of leaving it blocked.
            let _ = second.kill();
            ProcessResult { exit_code: 127, stdout: String::new(), stderr: error.to_string() }
        }
    };
    let status = second.wait()?;
    let second_result = ProcessResult {
        exit_code: code(status),
        stdout: read_all(&mut second_out),
        stderr: read_all(&mut second_err),
    };
    Ok((first_result, second_result))
}
