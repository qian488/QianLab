#![no_std]
#![no_main]

use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::panic::PanicInfo;

use qian_os_userland::{
    close, exec, exit, fnv1a, fork, net_http_get, net_info, net_ping, net_udp_recv, net_udp_send,
    open_flags, poll_key, qfs_list, qfs_mkdir, qfs_mount, qfs_unlink, read_all, serial_write,
    serial_write_hex32, serial_write_i64, serial_write_u64, set_output, sleep_ticks, wait, write,
    O_CREAT, O_TRUNC, O_WRONLY,
};

const STACK_SIZE: usize = 32 * 1024;
const LOCAL_FETCH_PORT: u16 = 41000;
const GATEWAY_IP_BE: u32 = 0x0a00_0202; // 10.0.2.2

#[repr(align(16))]
#[allow(dead_code)]
struct UserStack([u8; STACK_SIZE]);

#[no_mangle]
static mut SH_STACK: UserStack = UserStack([0; STACK_SIZE]);

struct StaticBuf<const N: usize>(UnsafeCell<[u8; N]>);
unsafe impl<const N: usize> Sync for StaticBuf<N> {}

static RC_BUF: StaticBuf<4096> = StaticBuf(UnsafeCell::new([0; 4096]));
static IO_BUF: StaticBuf<4096> = StaticBuf(UnsafeCell::new([0; 4096]));
static PKT_BUF: StaticBuf<1024> = StaticBuf(UnsafeCell::new([0; 1024]));
static HTTP_BUF: StaticBuf<{ 16 * 1024 }> = StaticBuf(UnsafeCell::new([0; 16 * 1024]));
static BG_PIDS: StaticBuf<32> = StaticBuf(UnsafeCell::new([0; 32]));
static BG_COUNT: StaticBuf<8> = StaticBuf(UnsafeCell::new([0; 8]));

global_asm!(
    ".section .text.entry,\"ax\",@progbits",
    ".global _start",
    "_start:",
    "    lea rsp, [rip + SH_STACK + 32768]",
    "    and rsp, -16",
    "    call sh_main",
    "    ud2",
);

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    serial_write("sh: panic\n");
    exit(99)
}

fn parse_u64(s: &str) -> Option<u64> {
    if s.is_empty() {
        return None;
    }
    let mut val = 0u64;
    for &b in s.as_bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(u64::from(b - b'0'))?;
    }
    Some(val)
}

fn parse_ipv4(s: &str) -> Option<u32> {
    let mut out = 0u32;
    let mut parts = 0usize;
    for part in s.split('.') {
        let octet = parse_u64(part)?;
        if octet > 255 {
            return None;
        }
        out = (out << 8) | (octet as u32);
        parts += 1;
    }
    (parts == 4).then_some(out)
}

fn format_get_req<'a>(buf: &'a mut [u8; 128], name: &str, offset: usize) -> &'a [u8] {
    let mut pos = 0usize;
    let prefix = b"GET ";
    buf[pos..pos + prefix.len()].copy_from_slice(prefix);
    pos += prefix.len();
    let nbytes = name.as_bytes();
    let nlen = nbytes.len().min(64);
    buf[pos..pos + nlen].copy_from_slice(&nbytes[..nlen]);
    pos += nlen;
    buf[pos] = b' ';
    pos += 1;

    let mut num = [0u8; 20];
    let mut npos = 0usize;
    let mut v = offset;
    if v == 0 {
        num[0] = b'0';
        npos = 1;
    } else {
        while v > 0 {
            num[npos] = b'0' + (v % 10) as u8;
            v /= 10;
            npos += 1;
        }
        num[..npos].reverse();
    }
    buf[pos..pos + npos].copy_from_slice(&num[..npos]);
    pos += npos;
    &buf[..pos]
}

fn cmd_fetch(port: u16, remote: &str, dest: &str) -> i64 {
    let ip_res = net_info();
    if ip_res < 0 {
        serial_write("sh: fetch net unavailable\n");
        return ip_res;
    }
    let fd = open_flags(dest, O_WRONLY | O_CREAT | O_TRUNC);
    if fd < 0 {
        serial_write("sh: fetch open failed=");
        serial_write_i64(fd);
        serial_write("\n");
        return fd;
    }

    let pkt = unsafe { &mut *PKT_BUF.0.get() };
    let mut req_buf = [0u8; 128];
    let mut total = 0usize;
    let mut chunks = 0u64;

    loop {
        let req = format_get_req(&mut req_buf, remote, total);
        let mut got_chunk: Option<usize> = None;
        for _attempt in 0..4 {
            let sent = net_udp_send(GATEWAY_IP_BE, LOCAL_FETCH_PORT, port, req);
            if sent < 0 {
                let _ = close(fd as u64);
                return sent;
            }
            let n = net_udp_recv(LOCAL_FETCH_PORT, pkt, 120);
            if n >= 8 && &pkt[0..2] == b"QK" {
                let rx_off = u32::from_le_bytes([pkt[2], pkt[3], pkt[4], pkt[5]]) as usize;
                let rx_len = u16::from_le_bytes([pkt[6], pkt[7]]) as usize;
                if rx_off == total && 8 + rx_len <= n as usize {
                    got_chunk = Some(rx_len);
                    break;
                }
            }
        }
        let Some(chunk_len) = got_chunk else {
            serial_write("sh: fetch timeout\n");
            let _ = close(fd as u64);
            return -110;
        };
        if chunk_len == 0 {
            break;
        }
        let wrote = write(fd as u64, &pkt[8..8 + chunk_len]);
        if wrote != chunk_len as i64 {
            serial_write("sh: fetch write failed=");
            serial_write_i64(wrote);
            serial_write("\n");
            let _ = close(fd as u64);
            return if wrote < 0 { wrote } else { -5 };
        }
        total += chunk_len;
        chunks += 1;
    }

    let closed = close(fd as u64);
    if closed < 0 {
        serial_write("sh: fetch close failed=");
        serial_write_i64(closed);
        serial_write("\n");
        return closed;
    }
    serial_write("sh: fetch ok remote=");
    serial_write(remote);
    serial_write(" dest=");
    serial_write(dest);
    serial_write(" bytes=");
    serial_write_u64(total as u64);
    serial_write(" chunks=");
    serial_write_u64(chunks);
    serial_write("\n");
    0
}

fn cmd_http(port: u16, path: &str, dest: &str) -> i64 {
    let ip_res = net_info();
    if ip_res < 0 {
        serial_write("sh: http net unavailable\n");
        return ip_res;
    }
    let buf = unsafe { &mut *HTTP_BUF.0.get() };
    let n = net_http_get(GATEWAY_IP_BE, port, path, buf);
    if n < 0 {
        serial_write("sh: http get failed=");
        serial_write_i64(n);
        serial_write("\n");
        return n;
    }
    let len = n as usize;
    let fd = open_flags(dest, O_WRONLY | O_CREAT | O_TRUNC);
    if fd < 0 {
        serial_write("sh: http open failed=");
        serial_write_i64(fd);
        serial_write("\n");
        return fd;
    }
    let mut off = 0usize;
    while off < len {
        let chunk = (len - off).min(2048);
        let wrote = write(fd as u64, &buf[off..off + chunk]);
        if wrote != chunk as i64 {
            let _ = close(fd as u64);
            serial_write("sh: http write failed=");
            serial_write_i64(wrote);
            serial_write("\n");
            return if wrote < 0 { wrote } else { -5 };
        }
        off += chunk;
    }
    let closed = close(fd as u64);
    if closed < 0 {
        serial_write("sh: http close failed=");
        serial_write_i64(closed);
        serial_write("\n");
        return closed;
    }
    let hash = fnv1a(&buf[..len]);
    serial_write("sh: http ok path=");
    serial_write(path);
    serial_write(" dest=");
    serial_write(dest);
    serial_write(" bytes=");
    serial_write_u64(len as u64);
    serial_write(" hash=");
    serial_write_hex32(hash);
    serial_write("\n");
    0
}

fn cmd_spawn_bg(path: &str, args: &[&str]) -> i64 {
    let pid = fork();
    if pid < 0 {
        return pid;
    }
    if pid == 0 {
        let rc = exec(path, args);
        serial_write("sh: bg exec failed=");
        serial_write_i64(rc);
        serial_write("\n");
        exit(127);
    }
    let count_bytes = unsafe { &mut *BG_COUNT.0.get() };
    let count = usize::from(count_bytes[0]);
    if count < 4 {
        let pid_bytes = unsafe { &mut *BG_PIDS.0.get() };
        pid_bytes[count * 8..(count + 1) * 8].copy_from_slice(&(pid as u64).to_le_bytes());
        count_bytes[0] = (count + 1) as u8;
    }
    serial_write("sh: bg pid=");
    serial_write_i64(pid);
    serial_write(" path=");
    serial_write(path);
    serial_write("\n");
    0
}

fn cmd_waitall() -> i64 {
    let count_bytes = unsafe { &mut *BG_COUNT.0.get() };
    let count = usize::from(count_bytes[0]);
    let pid_bytes = unsafe { &mut *BG_PIDS.0.get() };
    let mut first_err = 0i64;
    for i in 0..count {
        let mut raw = [0u8; 8];
        raw.copy_from_slice(&pid_bytes[i * 8..(i + 1) * 8]);
        let pid = u64::from_le_bytes(raw);
        let status = wait(pid);
        serial_write("sh: wait pid=");
        serial_write_u64(pid);
        serial_write(" status=");
        serial_write_i64(status);
        serial_write("\n");
        if status != 0 && first_err == 0 {
            first_err = if status < 0 { status } else { -status };
        }
    }
    count_bytes[0] = 0;
    first_err
}

fn cmd_exec(path: &str, args: &[&str]) -> i64 {
    let pid = fork();
    if pid < 0 {
        return pid;
    }
    if pid == 0 {
        let rc = exec(path, args);
        serial_write("sh: exec failed=");
        serial_write_i64(rc);
        serial_write("\n");
        exit(127);
    }
    wait(pid as u64)
}

fn run_line(line: &str) -> Result<bool, i64> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return Ok(false);
    }
    let mut parts = [""; 6];
    let mut count = 0usize;
    for token in trimmed.split_ascii_whitespace() {
        if count < parts.len() {
            parts[count] = token;
            count += 1;
        }
    }
    if count == 0 {
        return Ok(false);
    }

    match parts[0] {
        "mount" => {
            let format = count >= 2 && parts[1] == "format";
            let res = qfs_mount(format);
            serial_write("sh: mount format=");
            serial_write(if format { "1" } else { "0" });
            serial_write(" result=");
            serial_write_i64(res);
            serial_write("\n");
            if res < 0 {
                return Err(res);
            }
        }
        "mkdir" if count >= 2 => {
            let res = qfs_mkdir(parts[1]);
            if res < 0 && res != -17 {
                return Err(res);
            }
        }
        "rm" if count >= 2 => {
            let res = qfs_unlink(parts[1]);
            if res < 0 {
                return Err(res);
            }
        }
        "ls" => {
            let target = if count >= 2 { parts[1] } else { "/" };
            let buf = unsafe { &mut *IO_BUF.0.get() };
            let n = qfs_list(target, buf);
            if n < 0 {
                return Err(n);
            }
            serial_write("sh: ls ");
            serial_write(target);
            serial_write(" -> ");
            if let Ok(text) = core::str::from_utf8(&buf[..n as usize]) {
                for entry in text.split('\n') {
                    if !entry.is_empty() {
                        serial_write(entry);
                        serial_write(" ");
                    }
                }
            }
            serial_write("\n");
        }
        "cat" if count >= 2 => {
            let buf = unsafe { &mut *IO_BUF.0.get() };
            let Some(n) = read_all(parts[1], buf) else {
                return Err(-2);
            };
            serial_write("sh: cat ");
            serial_write(parts[1]);
            serial_write(" bytes=");
            serial_write_u64(n as u64);
            serial_write("\n");
        }
        "write" if count >= 3 => {
            let path = parts[1];
            let Some(after_cmd) = trimmed.strip_prefix("write") else {
                return Err(-22);
            };
            let after_cmd = after_cmd.trim_start();
            let Some(raw_text) = after_cmd.strip_prefix(path) else {
                return Err(-22);
            };
            let raw_text = raw_text.trim_start();
            let buf = unsafe { &mut *IO_BUF.0.get() };
            let mut out_len = 0usize;
            let bytes = raw_text.as_bytes();
            let mut idx = 0usize;
            while idx < bytes.len() && out_len < buf.len() {
                if bytes[idx] == b'\\' && idx + 1 < bytes.len() && bytes[idx + 1] == b'n' {
                    buf[out_len] = b'\n';
                    out_len += 1;
                    idx += 2;
                } else {
                    buf[out_len] = bytes[idx];
                    out_len += 1;
                    idx += 1;
                }
            }
            let fd = open_flags(path, O_WRONLY | O_CREAT | O_TRUNC);
            if fd < 0 {
                return Err(fd);
            }
            let wrote = write(fd as u64, &buf[..out_len]);
            let closed = close(fd as u64);
            if wrote != out_len as i64 || closed < 0 {
                return Err(if wrote < 0 { wrote } else { closed });
            }
            serial_write("sh: write path=");
            serial_write(path);
            serial_write(" bytes=");
            serial_write_u64(out_len as u64);
            serial_write("\n");
        }
        "compile" if count >= 3 => {
            let tool = {
                let fd = open_flags("/bin/qianc", 0);
                if fd >= 0 {
                    let _ = close(fd as u64);
                    "/bin/qianc"
                } else {
                    "/disk/bin/qianc"
                }
            };
            let status = cmd_exec(tool, &[parts[1], parts[2]]);
            serial_write("sh: compile src=");
            serial_write(parts[1]);
            serial_write(" dst=");
            serial_write(parts[2]);
            serial_write(" status=");
            serial_write_i64(status);
            serial_write("\n");
            if status != 0 {
                return Err(if status < 0 { status } else { -status });
            }
        }
        "cp" if count >= 3 => {
            let buf = unsafe { &mut *HTTP_BUF.0.get() };
            let Some(n) = read_all(parts[1], buf) else {
                return Err(-2);
            };
            let fd = open_flags(parts[2], O_WRONLY | O_CREAT | O_TRUNC);
            if fd < 0 {
                return Err(fd);
            }
            let mut off = 0usize;
            while off < n {
                let chunk = (n - off).min(2048);
                let wrote = write(fd as u64, &buf[off..off + chunk]);
                if wrote != chunk as i64 {
                    let _ = close(fd as u64);
                    return if wrote < 0 { Err(wrote) } else { Err(-5) };
                }
                off += chunk;
            }
            let closed = close(fd as u64);
            if closed < 0 {
                return Err(closed);
            }
            serial_write("sh: cp src=");
            serial_write(parts[1]);
            serial_write(" dest=");
            serial_write(parts[2]);
            serial_write(" bytes=");
            serial_write_u64(n as u64);
            serial_write("\n");
        }
        "ping" if count >= 2 => {
            let Some(ip) = parse_ipv4(parts[1]) else {
                return Err(-22);
            };
            let rtt = net_ping(ip, 1);
            if rtt < 0 {
                return Err(rtt);
            }
            serial_write("sh: ping ok ip=");
            serial_write(parts[1]);
            serial_write(" rtt_ticks=");
            serial_write_i64(rtt);
            serial_write("\n");
        }
        "fetch" if count >= 4 => {
            let Some(port) = parse_u64(parts[1]) else {
                return Err(-22);
            };
            let res = cmd_fetch(port as u16, parts[2], parts[3]);
            if res < 0 {
                return Err(res);
            }
        }
        "http" if count >= 4 => {
            let Some(port) = parse_u64(parts[1]) else {
                return Err(-22);
            };
            let res = cmd_http(port as u16, parts[2], parts[3]);
            if res < 0 {
                return Err(res);
            }
        }
        "exec" if count >= 2 => {
            let status = cmd_exec(parts[1], &parts[2..count]);
            serial_write("sh: exec path=");
            serial_write(parts[1]);
            serial_write(" status=");
            serial_write_i64(status);
            serial_write("\n");
            if status != 0 {
                return Err(if status < 0 { status } else { -status });
            }
        }
        "chain" if count >= 2 => {
            let rc = exec(parts[1], &parts[2..count]);
            return Err(rc);
        }
        "bg" if count >= 2 => {
            let res = cmd_spawn_bg(parts[1], &parts[2..count]);
            if res < 0 {
                return Err(res);
            }
        }
        "waitall" => {
            let res = cmd_waitall();
            if res < 0 {
                return Err(res);
            }
        }
        "play" if count >= 3 => {
            let vm = {
                let fd = open_flags("/bin/vm", 0);
                if fd >= 0 {
                    let _ = close(fd as u64);
                    "/bin/vm"
                } else {
                    "/disk/bin/vm"
                }
            };
            let status = cmd_exec(vm, &[parts[1], "none", parts[2]]);
            serial_write("sh: play path=");
            serial_write(parts[1]);
            serial_write(" status=");
            serial_write_i64(status);
            serial_write("\n");
            if status != 0 {
                return Err(if status < 0 { status } else { -status });
            }
        }
        "output" if count >= 2 => {
            let Some(v) = parse_u64(parts[1]) else {
                return Err(-22);
            };
            let _ = set_output(v as i64);
        }
        "exit" => {
            return Ok(true);
        }
        _ => {
            serial_write("sh: unknown cmd=");
            serial_write(parts[0]);
            serial_write("\n");
            return Err(-22);
        }
    }
    Ok(false)
}

fn scancode_to_ascii(code: u8) -> Option<u8> {
    match code {
        0x02 => Some(b'1'),
        0x03 => Some(b'2'),
        0x04 => Some(b'3'),
        0x05 => Some(b'4'),
        0x06 => Some(b'5'),
        0x07 => Some(b'6'),
        0x08 => Some(b'7'),
        0x09 => Some(b'8'),
        0x0a => Some(b'9'),
        0x0b => Some(b'0'),
        0x10 => Some(b'q'),
        0x11 => Some(b'w'),
        0x12 => Some(b'e'),
        0x13 => Some(b'r'),
        0x14 => Some(b't'),
        0x15 => Some(b'y'),
        0x16 => Some(b'u'),
        0x17 => Some(b'i'),
        0x18 => Some(b'o'),
        0x19 => Some(b'p'),
        0x1e => Some(b'a'),
        0x1f => Some(b's'),
        0x20 => Some(b'd'),
        0x21 => Some(b'f'),
        0x22 => Some(b'g'),
        0x23 => Some(b'h'),
        0x24 => Some(b'j'),
        0x25 => Some(b'k'),
        0x26 => Some(b'l'),
        0x2c => Some(b'z'),
        0x2d => Some(b'x'),
        0x2e => Some(b'c'),
        0x2f => Some(b'v'),
        0x30 => Some(b'b'),
        0x31 => Some(b'n'),
        0x32 => Some(b'm'),
        0x34 => Some(b'.'),
        0x35 => Some(b'/'),
        0x39 => Some(b' '),
        _ => None,
    }
}

#[no_mangle]
extern "C" fn sh_main() -> ! {
    serial_write("sh: QianOS 2.0 shell ready\n");
    let rc_buf = unsafe { &mut *RC_BUF.0.get() };
    if let Some(len) = read_all("/etc/rc.sh", rc_buf) {
        if let Ok(script) = core::str::from_utf8(&rc_buf[..len]) {
            for line in script.split('\n') {
                match run_line(line) {
                    Ok(true) => exit(0),
                    Ok(false) => {}
                    Err(err) => {
                        serial_write("sh: script error=");
                        serial_write_i64(err);
                        serial_write("\n");
                        exit(1);
                    }
                }
            }
            exit(0);
        }
    }

    // Interactive PS/2 shell loop when no /etc/rc.sh is present.
    let mut line_buf = [0u8; 128];
    let mut line_len = 0usize;
    serial_write("qian> ");
    loop {
        if let Some(code) = poll_key() {
            if code == 0x1c {
                serial_write("\n");
                if let Ok(cmd) = core::str::from_utf8(&line_buf[..line_len]) {
                    match run_line(cmd) {
                        Ok(true) => exit(0),
                        Ok(false) => {}
                        Err(err) => {
                            serial_write("err=");
                            serial_write_i64(err);
                            serial_write("\n");
                        }
                    }
                }
                line_len = 0;
                serial_write("qian> ");
            } else if code == 0x0e {
                line_len = line_len.saturating_sub(1);
            } else if let Some(ch) = scancode_to_ascii(code) {
                if line_len < line_buf.len() {
                    line_buf[line_len] = ch;
                    line_len += 1;
                    let s = [ch];
                    if let Ok(t) = core::str::from_utf8(&s) {
                        serial_write(t);
                    }
                }
            }
        } else {
            sleep_ticks(1);
        }
    }
}
