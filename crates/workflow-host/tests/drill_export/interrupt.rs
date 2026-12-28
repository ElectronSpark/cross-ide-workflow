//! A bounded pipe handshake. Never yield on EOF, timeout, stale state or partial input.
use super::{Value, digest, driver, frozen, json, page};
use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Child, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

struct Guard(Child);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn stop_after_first<T>(binding: &str, paused: impl FnOnce() -> T) -> (T, Value) {
    frozen();
    let source = digest(page("injected"));
    let mut child = Guard(
        driver("checks/gui_export.cjs", "interrupt")
            .args([&source, binding])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let output = child.0.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(output.take(8192)).lines() {
            if tx.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let receive = || -> Value {
        let line = rx
            .recv_timeout(Duration::from_secs(45))
            .expect("Chrome handshake interrupted");
        serde_json::from_str(&line).unwrap()
    };
    let mut ready = receive();
    assert_eq!(ready["phase"], "paused");
    assert_eq!(ready["source"], source);
    assert_eq!(ready["binding"], binding);
    assert_eq!(ready["state"].as_str().unwrap().len(), 64);
    let value = paused();
    writeln!(child.0.stdin.take().unwrap(), "stop {binding}").unwrap();
    let stopped = receive();
    ready["phase"] = json!("stopped");
    ready["furtherInputs"] = json!(0);
    ready["downloads"] = json!(0);
    assert_eq!(stopped, ready);
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "driver did not exit");
        thread::sleep(Duration::from_millis(10));
    }
    assert!(child.0.wait().unwrap().success());
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    reader.join().unwrap();
    frozen();
    println!("#100 interrupted browser receipt={stopped}");
    (value, stopped)
}
