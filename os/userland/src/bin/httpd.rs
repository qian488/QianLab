#![no_std]
#![no_main]

use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::panic::PanicInfo;

use qian_os_userland::{
    exit, fnv1a, net_info, net_tcp_accept, net_tcp_respond, read_all, read_exec_args, serial_write,
    serial_write_hex32, serial_write_i64, serial_write_u64,
};

const STACK_SIZE: usize = 32 * 1024;
const REQ_BUF_LEN: usize = 2048;
const BODY_BUF_LEN: usize = 16 * 1024;
const RESP_BUF_LEN: usize = 20 * 1024;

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

fn append_usize(buf: &mut [u8], pos: &mut usize, mut value: usize) -> bool {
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

fn build_vfs_path<'a>(path: &str, out: &'a mut [u8; 160]) -> Option<&'a str> {
    if !path.starts_with('/') || path.contains("..") {
        return None;
    }
    let prefix = b"/disk/www";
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
        || !append_usize(resp, &mut pos, body.len())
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

    if net_info() < 0 {
        serial_write("httpd: virtio-net unavailable\n");
        exit(2);
    }

    serial_write("httpd: listening port=");
    serial_write_u64(u64::from(port));
    serial_write(" root=/disk/www max=");
    serial_write_u64(max_requests);
    serial_write("\n");

    let req_buf = unsafe { &mut *REQ_BUF.0.get() };
    let body_buf = unsafe { &mut *BODY_BUF.0.get() };
    let resp_buf = unsafe { &mut *RESP_BUF.0.get() };

    let mut served = 0u64;
    loop {
        if max_requests > 0 && served >= max_requests {
            break;
        }
        let n = net_tcp_accept(port, req_buf, 1200);
        if n < 0 {
            serial_write("httpd: accept error=");
            serial_write_i64(n);
            serial_write("\n");
            exit(3);
        }
        let req_text = core::str::from_utf8(&req_buf[..n as usize]).unwrap_or("");
        let (method, target) = parse_request_target(req_text).unwrap_or(("BAD", "/"));

        let mut path_buf = [0u8; 160];
        let (status_code, status_line, ctype, body_slice): (u16, &str, &str, &[u8]) =
            if method != "GET" {
                (
                    405,
                    "405 Method Not Allowed",
                    "text/plain; charset=utf-8",
                    b"Method Not Allowed\n",
                )
            } else if let Some(vfs_path) = build_vfs_path(target, &mut path_buf) {
                if let Some(len) = read_all(vfs_path, body_buf) {
                    (200, "200 OK", content_type_for(vfs_path), &body_buf[..len])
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
        serial_write("httpd: served req=");
        serial_write_u64(served);
        serial_write(" method=");
        serial_write(method);
        serial_write(" path=");
        serial_write(target);
        serial_write(" status=");
        serial_write_u64(u64::from(status_code));
        serial_write(" body=");
        serial_write_u64(body_slice.len() as u64);
        serial_write(" hash=");
        serial_write_hex32(hash);
        serial_write("\n");
    }

    serial_write("httpd: shutdown served=");
    serial_write_u64(served);
    serial_write("\n");
    exit(0)
}
