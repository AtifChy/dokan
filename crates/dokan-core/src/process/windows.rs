use std::{io, os::windows::process::CommandExt, process::Stdio};

use process_wrap::tokio::{CommandWrap, CreationFlags, JobObject, KillOnDrop};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    time::{sleep, timeout},
};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

use super::{
    ProcessCommand, ProcessError, ProcessFailure, ProcessLimits, ProcessOutput, ProcessStream, Tail,
};
use crate::CancellationToken;

const READ_BYTES: usize = 16 * 1024;

#[derive(Default)]
struct Capture {
    stdout: Tail,
    stderr: Tail,
    status: Option<std::process::ExitStatus>,
}

impl Capture {
    fn bytes_read(&self) -> u64 {
        self.stdout
            .bytes_read
            .saturating_add(self.stderr.bytes_read)
    }

    fn finish(self) -> ProcessOutput {
        ProcessOutput {
            status: self.status,
            stdout: self.stdout.finish(),
            stderr: self.stderr.finish(),
        }
    }
}

pub(super) async fn run(
    request: &ProcessCommand,
    limits: ProcessLimits,
    cancel: &CancellationToken,
) -> Result<ProcessOutput, ProcessError> {
    let mut command = Command::new(&request.executable);
    if let Some(arguments) = &request.raw_args {
        command.as_std_mut().raw_arg(arguments);
    }
    command
        .args(&request.args)
        .current_dir(&request.directory)
        .env_clear()
        .envs(request.environment.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut command = CommandWrap::from(command);
    command.wrap(KillOnDrop).wrap(JobObject);
    if request.hide_window {
        command.wrap(CreationFlags(CREATE_NO_WINDOW.0));
    }
    tracing::debug!("Starting managed process");
    let mut child = command.spawn().map_err(|source| {
        ProcessError::new(
            ProcessFailure::Spawn {
                path: request.executable.clone(),
                source,
            },
            ProcessOutput::default(),
        )
    })?;
    let mut stdout = child.stdout().take();
    let mut stderr = child.stderr().take();
    let mut capture = Capture::default();

    // Keep the wrapped wait future alive across output reads. Recreating it
    // would interrupt the Job Object's descendant-wait operation.
    let result = async {
        let mut wait = child.wait();
        let deadline = sleep(limits.timeout);
        tokio::pin!(deadline);
        let mut out_buffer = [0; READ_BYTES];
        let mut err_buffer = [0; READ_BYTES];
        loop {
            if capture.status.is_some() && stdout.is_none() && stderr.is_none() {
                return Ok(());
            }
            let read_size = limits
                .max_output_bytes
                .saturating_sub(capture.bytes_read())
                .saturating_add(1)
                .min(READ_BYTES as u64) as usize;
            tokio::select! {
                _ = cancel.cancelled() => return Err(ProcessFailure::Cancelled),
                _ = &mut deadline => return Err(ProcessFailure::Timeout),
                status = &mut wait, if capture.status.is_none() => {
                    capture.status = Some(status.map_err(ProcessFailure::Wait)?);
                }
                read = read_pipe(&mut stdout, &mut out_buffer[..read_size]), if stdout.is_some() => {
                    let count = read.map_err(|source| ProcessFailure::Read {
                        stream: ProcessStream::Stdout,
                        source,
                    })?;
                    if count == 0 {
                        stdout = None;
                    } else {
                        capture.stdout.push(&out_buffer[..count], limits.tail_bytes);
                    }
                }
                read = read_pipe(&mut stderr, &mut err_buffer[..read_size]), if stderr.is_some() => {
                    let count = read.map_err(|source| ProcessFailure::Read {
                        stream: ProcessStream::Stderr,
                        source,
                    })?;
                    if count == 0 {
                        stderr = None;
                    } else {
                        capture.stderr.push(&err_buffer[..count], limits.tail_bytes);
                    }
                }
            }
            if capture.bytes_read() > limits.max_output_bytes {
                return Err(ProcessFailure::OutputLimit {
                    limit: limits.max_output_bytes,
                });
            }
        }
    }
    .await;

    if let Err(failure) = result {
        let mut cleanup_failures = Vec::new();
        if let Err(error) = child.start_kill() {
            cleanup_failures.push(ProcessFailure::Terminate(error));
        }
        let cleanup = async {
            let (status, (), ()) = tokio::try_join!(
                async { child.wait().await.map_err(ProcessFailure::Wait) },
                drain(
                    &mut stdout,
                    &mut capture.stdout,
                    limits.tail_bytes,
                    ProcessStream::Stdout
                ),
                drain(
                    &mut stderr,
                    &mut capture.stderr,
                    limits.tail_bytes,
                    ProcessStream::Stderr
                ),
            )?;
            Ok::<_, ProcessFailure>(status)
        };
        match timeout(limits.cleanup_timeout, cleanup).await {
            Ok(Ok(status)) => capture.status = Some(status),
            Ok(Err(error)) => cleanup_failures.push(error),
            Err(_) => cleanup_failures.push(ProcessFailure::CleanupTimeout),
        }
        tracing::debug!(
            stdout_bytes = capture.stdout.bytes_read,
            stderr_bytes = capture.stderr.bytes_read,
            cleanup_failures = cleanup_failures.len(),
            "Managed process failed"
        );
        let mut error = ProcessError::new(failure, capture.finish());
        error.cleanup_failures = cleanup_failures;
        return Err(error);
    }

    let output = capture.finish();
    tracing::debug!(
        stdout_bytes = output.stdout.bytes_read,
        stderr_bytes = output.stderr.bytes_read,
        "Managed process finished"
    );
    match output.status {
        Some(status)
            if status
                .code()
                .is_some_and(|code| request.success_codes.contains(&code)) =>
        {
            Ok(output)
        }
        Some(status) => Err(ProcessError::new(ProcessFailure::Exit { status }, output)),
        None => Err(ProcessError::new(
            ProcessFailure::Wait(io::Error::other("process exit status is missing")),
            output,
        )),
    }
}

async fn read_pipe<T: AsyncRead + Unpin>(
    pipe: &mut Option<T>,
    buffer: &mut [u8],
) -> io::Result<usize> {
    match pipe {
        Some(pipe) => pipe.read(buffer).await,
        None => Ok(0),
    }
}

async fn drain<T: AsyncRead + Unpin>(
    pipe: &mut Option<T>,
    tail: &mut Tail,
    limit: usize,
    stream: ProcessStream,
) -> Result<(), ProcessFailure> {
    let mut buffer = [0; READ_BYTES];
    loop {
        let count = read_pipe(pipe, &mut buffer)
            .await
            .map_err(|source| ProcessFailure::Read { stream, source })?;
        if count == 0 {
            *pipe = None;
            return Ok(());
        }
        tail.push(&buffer[..count], limit);
    }
}
