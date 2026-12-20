#![no_std]
#![no_main]

use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::panic::PanicInfo;

use qian_os_userland::{
    close, exec, exit, fnv1a, fork, net_info, net_tcp_accept, net_tcp_respond, open, qfs_list,
    qfs_mkdir, qfs_read, qfs_write, read_exec_args, serial_write, serial_write_i64, ticks, wait,
};

const STACK_SIZE: usize = 32 * 1024;
const REQ_BUF_LEN: usize = 4096;
const BODY_BUF_LEN: usize = 16 * 1024;
const RESP_BUF_LEN: usize = 20 * 1024;
const LIST_BUF_LEN: usize = 1024;

#[repr(align(16))]
#[allow(dead_code)]
struct UserStack([u8; STACK_SIZE]);

#[no_mangle]
static mut HTTPD_STACK: UserStack = UserStack([0; STACK_SIZE]);

struct StaticBuf<const N: usize>(UnsafeCell<[u8; N]>);
unsafe impl<const N: usize> Sync for StaticBuf<N> {}

static REQ_BUF: StaticBuf<REQ_BUF_LEN> = StaticBuf(UnsafeCell::new([0; REQ_BUF_LEN]));
static BODY_BUF: StaticBuf<BODY_BUF_LEN> = StaticBuf(UnsafeCell::new([0; BODY_BUF_LEN]));
static RESP_BUF: StaticBuf<RESP_BUF_LEN> = StaticBuf(UnsafeCell::new([0; RESP_BUF_LEN]));
static LIST_BUF: StaticBuf<LIST_BUF_LEN> = StaticBuf(UnsafeCell::new([0; LIST_BUF_LEN]));

global_asm!(
    ".section .text.entry,\"ax\",@progbits",
    ".global _start",
    "_start:",
    "    mov rdi, rsp",
    "    lea rsp, [rip + HTTPD_STACK + 32768]",
    "    and rsp, -16",
    "    call httpd_main",
    "    ud2",
);

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    serial_write("httpd: panic\n");
    exit(102)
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

fn append_bytes(buf: &mut [u8], pos: &mut usize, src: &[u8]) -> bool {
    if *pos + src.len() > buf.len() {
        return false;
    }
    buf[*pos..*pos + src.len()].copy_from_slice(src);
    *pos += src.len();
    true
}

fn append_u64(buf: &mut [u8], pos: &mut usize, mut value: u64) -> bool {
    let mut num = [0u8; 20];
    let mut len = 0usize;
    if value == 0 {
        num[0] = b'0';
        len = 1;
    } else {
        while value > 0 {
            num[len] = b'0' + (value % 10) as u8;
            value /= 10;
            len += 1;
        }
        num[..len].reverse();
    }
    append_bytes(buf, pos, &num[..len])
}

fn append_hex32(buf: &mut [u8], pos: &mut usize, value: u32) -> bool {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 8];
    for (i, slot) in out.iter_mut().enumerate() {
        let shift = (7 - i) * 4;
        *slot = HEX[((value >> shift) & 0xf) as usize];
    }
    append_bytes(buf, pos, &out)
}

fn append_i64(buf: &mut [u8], pos: &mut usize, value: i64) -> bool {
    if value < 0 {
        append_bytes(buf, pos, b"-") && append_u64(buf, pos, value.unsigned_abs())
    } else {
        append_u64(buf, pos, value as u64)
    }
}

fn log_line(buf: &[u8], len: usize) {
    if let Ok(text) = core::str::from_utf8(&buf[..len]) {
        serial_write(text);
    }
}

fn content_type_for(path: &str) -> &'static str {
    if path.ends_with(".html") || path.ends_with(".htm") {
        "text/html; charset=utf-8"
    } else if path.ends_with(".json") {
        "application/json"
    } else if path.ends_with(".txt") {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

fn parse_request_target(req: &str) -> Option<(&str, &str)> {
    let first_line = req.split("\r\n").next()?;
    let mut parts = first_line.split(' ');
    let method = parts.next()?;
    let raw_path = parts.next()?;
    let path = raw_path.split('?').next().unwrap_or(raw_path);
    Some((method, path))
}

fn build_qfs_path<'a>(path: &str, out: &'a mut [u8; 160]) -> Option<&'a str> {
    if !path.starts_with('/') || path.contains("..") {
        return None;
    }
    let prefix = b"/www";
    let mut pos = 0usize;
    if !append_bytes(out, &mut pos, prefix) {
        return None;
    }
    let suffix = if path == "/" { "/index.html" } else { path };
    if !append_bytes(out, &mut pos, suffix.as_bytes()) {
        return None;
    }
    core::str::from_utf8(&out[..pos]).ok()
}

fn build_status_json(buf: &mut [u8], served: u64, port: u16) -> usize {
    let mut pos = 0usize;
    let _ = append_bytes(
        buf,
        &mut pos,
        b"{\"os\":\"QianOS 2.0\",\"arch\":\"x86_64\",\"ip\":\"10.0.2.15\",\"port\":",
    );
    let _ = append_u64(buf, &mut pos, u64::from(port));
    let _ = append_bytes(buf, &mut pos, b",\"ticks\":");
    let _ = append_u64(buf, &mut pos, ticks());
    let _ = append_bytes(buf, &mut pos, b",\"served\":");
    let _ = append_u64(buf, &mut pos, served);
    let _ = append_bytes(buf, &mut pos, b",\"root\":\"/disk/www\"}\n");
    pos
}

fn build_files_json(buf: &mut [u8], list_buf: &mut [u8]) -> usize {
    let mut pos = 0usize;
    let _ = append_bytes(buf, &mut pos, b"{\"dir\":\"/www\",\"files\":[");
    let n = qfs_list("/www", list_buf);
    if n > 0 {
        if let Ok(listing) = core::str::from_utf8(&list_buf[..n as usize]) {
            let mut first = true;
            for entry in listing.split('\n') {
                if entry.is_empty() {
                    continue;
                }
                if !first {
                    let _ = append_bytes(buf, &mut pos, b",");
                }
                first = false;
                let _ = append_bytes(buf, &mut pos, b"\"");
                let _ = append_bytes(buf, &mut pos, entry.as_bytes());
                let _ = append_bytes(buf, &mut pos, b"\"");
            }
        }
    }
    let _ = append_bytes(buf, &mut pos, b"]}\n");
    pos
}

fn run_child(path: &str, args: &[&str]) -> i64 {
    let pid = fork();
    if pid < 0 {
        return pid;
    }
    if pid == 0 {
        let _ = exec(path, args);
        exit(127);
    }
    wait(pid as u64)
}

fn find_tool(primary: &'static str, fallback: &'static str) -> &'static str {
    let fd = open(primary);
    if fd >= 0 {
        let _ = close(fd as u64);
        primary
    } else {
        fallback
    }
}

fn handle_api_compile(req_text: &str, body_buf: &mut [u8]) -> (u16, &'static str, usize) {
    let Some((_, src)) = req_text.split_once("\r\n\r\n") else {
        let mut pos = 0usize;
        let _ = append_bytes(
            body_buf,
            &mut pos,
            b"{\"ok\":false,\"error\":\"missing body\"}\n",
        );
        return (400, "400 Bad Request", pos);
    };
    let src_bytes = src.as_bytes();
    if src_bytes.is_empty() {
        let mut pos = 0usize;
        let _ = append_bytes(
            body_buf,
            &mut pos,
            b"{\"ok\":false,\"error\":\"empty source\"}\n",
        );
        return (400, "400 Bad Request", pos);
    }
    let _ = qfs_mkdir("/src");
    let _ = qfs_mkdir("/bin");
    let wres = qfs_write("/src/web.qian", src_bytes);
    if wres < 0 {
        let mut pos = 0usize;
        let _ = append_bytes(
            body_buf,
            &mut pos,
            b"{\"ok\":false,\"error\":\"qfs write failed\"}\n",
        );
        return (500, "500 Internal Server Error", pos);
    }

    let qianc = find_tool("/bin/qianc", "/disk/bin/qianc");
    let compile_status = run_child(qianc, &["/disk/src/web.qian", "/disk/bin/web.qbc"]);
    let mut qbc_bytes = 0usize;
    let mut qbc_hash = 0u32;
    let mut vm_status = -1i64;
    if compile_status == 0 {
        for off in (0..body_buf.len()).step_by(4096) {
            body_buf[off] = 0;
        }
        let n = qfs_read("/bin/web.qbc", body_buf);
        if n > 0 {
            qbc_bytes = n as usize;
            qbc_hash = fnv1a(&body_buf[..qbc_bytes]);
        }
        let vm = find_tool("/bin/vm", "/disk/bin/vm");
        vm_status = run_child(vm, &["/disk/bin/web.qbc", "none", "0"]);
    }

    let mut pos = 0usize;
    let ok = compile_status == 0 && vm_status == 0;
    let _ = append_bytes(body_buf, &mut pos, b"{\"ok\":");
    let _ = append_bytes(body_buf, &mut pos, if ok { b"true" } else { b"false" });
    let _ = append_bytes(body_buf, &mut pos, b",\"src_bytes\":");
    let _ = append_u64(body_buf, &mut pos, src_bytes.len() as u64);
    let _ = append_bytes(body_buf, &mut pos, b",\"qbc_bytes\":");
    let _ = append_u64(body_buf, &mut pos, qbc_bytes as u64);
    let _ = append_bytes(body_buf, &mut pos, b",\"qbc_hash\":\"");
    let _ = append_hex32(body_buf, &mut pos, qbc_hash);
    let _ = append_bytes(body_buf, &mut pos, b"\",\"compile_status\":");
    let _ = append_i64(body_buf, &mut pos, compile_status);
    let _ = append_bytes(body_buf, &mut pos, b",\"vm_status\":");
    let _ = append_i64(body_buf, &mut pos, vm_status);
    let _ = append_bytes(
        body_buf,
        &mut pos,
        b",\"src\":\"/disk/src/web.qian\",\"qbc\":\"/disk/bin/web.qbc\"}\n",
    );
    if ok {
        (200, "200 OK", pos)
    } else {
        (422, "422 Unprocessable Entity", pos)
    }
}

fn build_http_response(
    resp: &mut [u8],
    status_line: &str,
    content_type: &str,
    body: &[u8],
) -> Option<usize> {
    let mut pos = 0usize;
    if !append_bytes(resp, &mut pos, b"HTTP/1.0 ")
        || !append_bytes(resp, &mut pos, status_line.as_bytes())
        || !append_bytes(
            resp,
            &mut pos,
            b"\r\nServer: QianOS-2.0-httpd\r\nContent-Type: ",
        )
        || !append_bytes(resp, &mut pos, content_type.as_bytes())
        || !append_bytes(resp, &mut pos, b"\r\nContent-Length: ")
        || !append_u64(resp, &mut pos, body.len() as u64)
        || !append_bytes(resp, &mut pos, b"\r\nConnection: close\r\n\r\n")
        || !append_bytes(resp, &mut pos, body)
    {
        return None;
    }
    Some(pos)
}

#[no_mangle]
extern "C" fn httpd_main(initial_rsp: usize) -> ! {
    let mut args = [""; 8];
    let argc = unsafe { read_exec_args(initial_rsp, &mut args) };
    let port = if argc >= 1 {
        parse_u64(args[0]).unwrap_or(8080) as u16
    } else {
        8080
    };
    let max_requests = if argc >= 2 {
        parse_u64(args[1]).unwrap_or(0)
    } else {
        0
    };

    let req_buf = unsafe { &mut *REQ_BUF.0.get() };
    let body_buf = unsafe { &mut *BODY_BUF.0.get() };
    let resp_buf = unsafe { &mut *RESP_BUF.0.get() };
    let list_buf = unsafe { &mut *LIST_BUF.0.get() };
    // Ensure all static buffers are private-writable before off-RUNTIME syscalls.
    req_buf[0] = 0;
    body_buf[0] = 0;
    list_buf[0] = 0;

    if net_info() < 0 {
        serial_write("httpd: virtio-net unavailable\n");
        exit(2);
    }

    {
        let mut line = [0u8; 128];
        let mut pos = 0usize;
        let _ = append_bytes(&mut line, &mut pos, b"httpd: listening port=");
        let _ = append_u64(&mut line, &mut pos, u64::from(port));
        let _ = append_bytes(&mut line, &mut pos, b" root=/disk/www max=");
        let _ = append_u64(&mut line, &mut pos, max_requests);
        let _ = append_bytes(&mut line, &mut pos, b"\n");
        log_line(&line, pos);
    }

    let mut served = 0u64;
    loop {
        if max_requests > 0 && served >= max_requests {
            break;
        }
        // Re-touch buffers in case a prior POST /api/compile forked and marked pages COW.
        req_buf[0] = 0;
        for off in (0..body_buf.len()).step_by(4096) {
            body_buf[off] = 0;
        }
        list_buf[0] = 0;
        let n = net_tcp_accept(port, req_buf, 1200);
        if n < 0 {
            let mut line = [0u8; 64];
            let mut pos = 0usize;
            let _ = append_bytes(&mut line, &mut pos, b"httpd: accept error=");
            let _ = append_i64(&mut line, &mut pos, n);
            let _ = append_bytes(&mut line, &mut pos, b"\n");
            log_line(&line, pos);
            exit(3);
        }
        let req_text = core::str::from_utf8(&req_buf[..n as usize]).unwrap_or("");
        let (method, target) = parse_request_target(req_text).unwrap_or(("BAD", "/"));

        let mut path_buf = [0u8; 160];
        let (status_code, status_line, ctype, body_slice): (u16, &str, &str, &[u8]) =
            if method == "POST" && target == "/api/compile" {
                let (code, sline, len) = handle_api_compile(req_text, body_buf);
                (code, sline, "application/json", &body_buf[..len])
            } else if method != "GET" {
                (
                    405,
                    "405 Method Not Allowed",
                    "text/plain; charset=utf-8",
                    b"Method Not Allowed\n",
                )
            } else if target == "/api/status" {
                let len = build_status_json(body_buf, served, port);
                (200, "200 OK", "application/json", &body_buf[..len])
            } else if target == "/api/files" {
                let len = build_files_json(body_buf, list_buf);
                (200, "200 OK", "application/json", &body_buf[..len])
            } else if let Some(qfs_path) = build_qfs_path(target, &mut path_buf) {
                let len = qfs_read(qfs_path, body_buf);
                if len >= 0 {
                    (
                        200,
                        "200 OK",
                        content_type_for(qfs_path),
                        &body_buf[..len as usize],
                    )
                } else {
                    (
                        404,
                        "404 Not Found",
                        "text/plain; charset=utf-8",
                        b"404 Not Found (QianOS QianFS)\n",
                    )
                }
            } else {
                (
                    400,
                    "400 Bad Request",
                    "text/plain; charset=utf-8",
                    b"Bad Request\n",
                )
            };

        let Some(resp_len) = build_http_response(resp_buf, status_line, ctype, body_slice) else {
            serial_write("httpd: response buffer overflow\n");
            exit(4);
        };
        let sent = net_tcp_respond(&resp_buf[..resp_len]);
        if sent < 0 {
            serial_write("httpd: respond error=");
            serial_write_i64(sent);
            serial_write("\n");
            exit(5);
        }

        served += 1;
        let hash = fnv1a(body_slice);
        {
            let mut line = [0u8; 192];
            let mut pos = 0usize;
            let _ = append_bytes(&mut line, &mut pos, b"httpd: served req=");
            let _ = append_u64(&mut line, &mut pos, served);
            let _ = append_bytes(&mut line, &mut pos, b" method=");
            let _ = append_bytes(&mut line, &mut pos, method.as_bytes());
            let _ = append_bytes(&mut line, &mut pos, b" path=");
            let _ = append_bytes(&mut line, &mut pos, target.as_bytes());
            let _ = append_bytes(&mut line, &mut pos, b" status=");
            let _ = append_u64(&mut line, &mut pos, u64::from(status_code));
            let _ = append_bytes(&mut line, &mut pos, b" body=");
            let _ = append_u64(&mut line, &mut pos, body_slice.len() as u64);
            let _ = append_bytes(&mut line, &mut pos, b" hash=");
            let _ = append_hex32(&mut line, &mut pos, hash);
            let _ = append_bytes(&mut line, &mut pos, b"\n");
            log_line(&line, pos);
        }
    }

    {
        let mut line = [0u8; 64];
        let mut pos = 0usize;
        let _ = append_bytes(&mut line, &mut pos, b"httpd: shutdown served=");
        let _ = append_u64(&mut line, &mut pos, served);
        let _ = append_bytes(&mut line, &mut pos, b"\n");
        log_line(&line, pos);
    }
    exit(0)
}
