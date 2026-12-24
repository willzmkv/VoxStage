//! Async stdio JSON-Lines client for the Python sidecar (`sidecar.py`),
//! guarded by a Windows Job Object (`KILL_ON_JOB_CLOSE`) so no grandchild survives crash/exit.
#![allow(dead_code)]

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::{oneshot, Mutex},
};

#[cfg(windows)]
pub struct JobGuard(isize);

#[cfg(windows)]
impl JobGuard {
    pub fn create_kill_on_close() -> Option<Self> {
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                windows_sys::Win32::Foundation::CloseHandle(handle);
                return None;
            }
            Some(Self(handle as isize))
        }
    }

    pub fn assign_child(&self, child: &Child) {
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE};
        let Some(pid) = child.id() else { return };
        unsafe {
            let proc_handle = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
            if !proc_handle.is_null() {
                let _ = AssignProcessToJobObject(self.0 as _, proc_handle);
                windows_sys::Win32::Foundation::CloseHandle(proc_handle);
            }
        }
    }
}

#[cfg(windows)]
impl Drop for JobGuard {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0 as _);
        }
    }
}

pub fn rotate_log_if_large(path: &Path, max_bytes: u64) {
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.len() >= max_bytes {
            let backup = path.with_extension("log.1");
            let _ = std::fs::remove_file(&backup);
            let _ = std::fs::rename(path, backup);
        }
    }
}

pub struct SidecarClient {
    stdin: Mutex<ChildStdin>,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value, String>>>>>,
    child: Mutex<Option<Child>>,
    #[cfg(windows)]
    _job: Option<JobGuard>,
}

impl SidecarClient {
    pub fn spawn(python_exe: &Path, sidecar_script: &Path, work_dir: &Path, data_dir: &Path) -> Result<Arc<Self>, String> {
        let mut cmd = Command::new(python_exe);
        cmd.arg("-u")
            .arg(sidecar_script)
            .current_dir(work_dir)
            .env("VOXSTAGE_APP_ROOT", work_dir)
            .env("VOXSTAGE_DATA_DIR", data_dir)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        let mut child = cmd
            .spawn()
            .map_err(|err| format!("Falha ao iniciar sidecar Python: {err}"))?;

        #[cfg(windows)]
        let job = {
            let j = JobGuard::create_kill_on_close();
            if let Some(guard) = &j {
                guard.assign_child(&child);
            }
            j
        };

        let stdin = child.stdin.take().ok_or("stdin indisponível no sidecar.")?;
        let stdout = child.stdout.take().ok_or("stdout indisponível no sidecar.")?;
        let stderr = child.stderr.take();
        let pending: Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value, String>>>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let pending_reader = pending.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Ok(val) = serde_json::from_str::<Value>(&line) {
                    let id = val["id"].as_str().unwrap_or_default();
                    if let Some(tx) = pending_reader.lock().await.remove(id) {
                        if val["ok"] == true {
                            let _ = tx.send(Ok(val["data"].clone()));
                        } else {
                            let msg = val["error"]
                                .as_str()
                                .unwrap_or("Erro no sidecar.")
                                .to_string();
                            let _ = tx.send(Err(msg));
                        }
                    }
                }
            }
            // Sidecar exited: wake all pending callers with an explicit error.
            let mut guard = pending_reader.lock().await;
            for (_, tx) in guard.drain() {
                let _ = tx.send(Err("Sidecar Python encerrado.".to_string()));
            }
        });

        if let Some(err_stream) = stderr {
            let log_path = data_dir.join("voxstage-sidecar.log");
            tokio::spawn(async move {
                rotate_log_if_large(&log_path, 5 * 1024 * 1024);
                let mut lines = BufReader::new(err_stream).lines();
                let mut file = tokio::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log_path)
                    .await
                    .ok();
                while let Ok(Some(line)) = lines.next_line().await {
                    if let Some(f) = file.as_mut() {
                        use tokio::io::AsyncWriteExt;
                        let _ = f.write_all(format!("{line}\n").as_bytes()).await;
                    }
                }
            });
        }

        Ok(Arc::new(Self {
            stdin: Mutex::new(stdin),
            pending,
            child: Mutex::new(Some(child)),
            #[cfg(windows)]
            _job: job,
        }))
    }

    pub async fn call(&self, op: &str, args: Value, timeout: Duration) -> Result<Value, String> {
        let id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id.clone(), tx);

        let line = format!("{}\n", json!({ "id": id, "op": op, "args": args }));
        {
            let mut stdin = self.stdin.lock().await;
            if let Err(err) = stdin.write_all(line.as_bytes()).await {
                self.pending.lock().await.remove(&id);
                return Err(format!("Falha ao enviar comando ao sidecar: {err}"));
            }
            if let Err(err) = stdin.flush().await {
                self.pending.lock().await.remove(&id);
                return Err(format!("Falha ao descarregar pipe do sidecar: {err}"));
            }
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err("Resposta do sidecar cancelada.".to_string()),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(format!("Timeout aguardando resposta do sidecar ({op})."))
            }
        }
    }

    pub async fn shutdown(&self) {
        if let Some(mut child) = self.child.lock().await.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }
}

pub fn repo_root_for_tests() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sidecar_ping_and_unknown_op() {
        let root = repo_root_for_tests();
        let script = root.join("sidecar.py");
        assert!(script.is_file(), "sidecar.py should exist at repo root");
        let python = if cfg!(windows) {
            PathBuf::from("python")
        } else {
            PathBuf::from("python3")
        };
        let dir = std::env::temp_dir().join(format!("voxstage-sidecar-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let client = SidecarClient::spawn(&python, &script, &root, &dir)
            .expect("sidecar spawn should succeed when python is installed");
        let pong = client
            .call("ping", json!({}), Duration::from_secs(10))
            .await
            .expect("ping should succeed");
        assert_eq!(pong["pong"], true);
        assert_eq!(pong["version"], "2.1.0");

        let err = client
            .call("does_not_exist", json!({}), Duration::from_secs(5))
            .await
            .expect_err("unknown op should return error");
        assert!(err.contains("Operação desconhecida"));

        client.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
