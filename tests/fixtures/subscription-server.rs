//! Stdio-only test double compiled for the test host; it never consults account credentials.
use std::{
    env, fs,
    io::{self, BufRead, Write},
};

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    assert_eq!(
        args,
        [
            "app-server",
            "--listen",
            "stdio://",
            "-c",
            "analytics.enabled=false"
        ]
    );
    let own_exe = env::current_exe()?;
    let dir = own_exe.parent().unwrap();
    let mut trace = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("trace"))?;
    let mut stdout = io::stdout().lock();
    for frame in io::stdin().lock().lines() {
        let line = frame?;
        // Only trace allowlisted method names, never request content.
        let (method, reply) = if line.contains(r#""method":"initialize""#) {
            (
                "initialize",
                Some(r#"{"id":1,"result":{"userAgent":"synthetic"}}"#.to_owned()),
            )
        } else if line.contains(r#""method":"initialized""#) {
            ("initialized", None)
        } else if line.contains(r#""method":"account/read""#) {
            assert!(line.contains(r#""refreshToken":false"#));
            (
                "account/read",
                Some(fs::read_to_string(dir.join("account-reply"))?),
            )
        } else if line.contains(r#""method":"account/rateLimits/read""#) {
            (
                "account/rateLimits/read",
                Some(fs::read_to_string(dir.join("limits-reply"))?),
            )
        } else {
            ("unexpected", None)
        };
        writeln!(trace, "{method}")?;
        assert_ne!(method, "unexpected");
        if let Some(reply) = reply {
            writeln!(stdout, "{}", reply.trim_end())?;
            stdout.flush()?;
        }
    }
    Ok(())
}
