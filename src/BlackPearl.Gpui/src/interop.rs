//! Shared process management for the opt-in .NET compatibility checks.
use std::{
    io::Write,
    process::{Child, Command, Stdio},
    time::Duration,
};

pub fn server() -> String {
    let endpoint =
        std::env::var("BLACKPEARL_TEST_SERVER").expect("Use scripts/check-gpui-interop.py");
    let url = url::Url::parse(&endpoint).unwrap();
    assert_eq!(url.scheme(), "http");
    assert_eq!(url.host_str(), Some("127.0.0.1"));
    endpoint
}

pub fn movie() -> Vec<u8> {
    (0..300000).map(|i| (i % 251) as u8).collect()
}

pub struct Desktop(Child);

impl Desktop {
    pub fn start(test: &str, dir: &std::path::Path, input: &str) -> Self {
        let dll = std::env::var_os("BLACKPEARL_TEST_PEER").expect("Missing desktop fixture");
        let mut child = Self(
            Command::new("dotnet")
                .arg(dll)
                .arg(test)
                .current_dir(dir)
                .stdin(Stdio::piped())
                .spawn()
                .expect("Start the desktop fixture"),
        );
        writeln!(child.0.stdin.take().unwrap(), "{input}").unwrap();
        child
    }

    pub fn done(&mut self) -> bool {
        if let Some(status) = self.0.try_wait().unwrap() {
            assert!(status.success(), "Desktop fixture exited with {status}");
            true
        } else {
            false
        }
    }

    pub async fn finish(&mut self) {
        while !self.done() {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
