#![cfg(target_os = "linux")]

use std::process::Stdio;

use rustix::pty::{OpenptFlags, ioctl_tiocgptpeer, openpt, unlockpt};
use rustix::termios::{Winsize, tcsetwinsize};

pub fn terminal(columns: u16) -> (Stdio, impl Fn(&str) -> String) {
    let flags = OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC;
    let master = openpt(flags).unwrap();
    unlockpt(&master).unwrap();
    let slave = ioctl_tiocgptpeer(&master, flags).unwrap();
    tcsetwinsize(
        &slave,
        Winsize {
            ws_row: 24,
            ws_col: columns,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .unwrap();
    // The kernel hands output over in the background, so a single read can miss
    // the end. Wait for the expected text and return what arrived either way.
    (Stdio::from(slave), move |expected| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut bytes = Vec::new();
        loop {
            let ready = rustix::io::ioctl_fionread(&master).unwrap() as usize;
            if ready > 0 {
                let mut chunk = vec![0; ready];
                let count = rustix::io::read(&master, &mut chunk).unwrap();
                bytes.extend_from_slice(&chunk[..count]);
            }
            let text = String::from_utf8_lossy(&bytes);
            if text.contains(expected) || std::time::Instant::now() > deadline {
                return text.into_owned();
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    })
}
