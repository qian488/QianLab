#![no_std]
#![no_main]

use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::panic::PanicInfo;

use qian_os_userland::{
    close, exit, net_irq_count, poll, read, read_exec_args, serial_write, serial_write_i64,
    serial_write_u64, set_output, sock_accept, sock_listen, write, PollFd, POLLHUP, POLLIN,
};

const STACK_SIZE: usize = 32 * 1024;
const MAX_CLIENTS: usize = 4;

#[repr(align(16))]
#[allow(dead_code)]
struct UserStack([u8; STACK_SIZE]);

#[no_mangle]
static mut REACTOR_STACK: UserStack = UserStack([0; STACK_SIZE]);

struct StaticBuf<const N: usize>(UnsafeCell<[u8; N]>);
unsafe impl<const N: usize> Sync for StaticBuf<N> {}

static CLIENT_BUFS: StaticBuf<{ MAX_CLIENTS * 512 }> =
    StaticBuf(UnsafeCell::new([0; MAX_CLIENTS * 512]));
static RESP_BUF: StaticBuf<512> = StaticBuf(UnsafeCell::new([0; 512]));

global_asm!(
    ".section .text.entry,\"ax\",@progbits",
    ".global _start",
    "_start:",
    "    mov rdi, rsp",
    "    lea rsp, [rip + REACTOR_STACK + 32768]",
    "    and rsp, -16",
    "    call reactor_main",
    "    ud2",
);

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    serial_write("reactor: panic\n");
    exit(104)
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

fn append_bytes(buf: &mut [u8], pos: &mut usize, src: &[u8]) {
    let take = src.len().min(buf.len() - *pos);
    buf[*pos..*pos + take].copy_from_slice(&src[..take]);
    *pos += take;
}

fn append_u64(buf: &mut [u8], pos: &mut usize, mut value: u64) {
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
    append_bytes(buf, pos, &num[..len]);
}

#[no_mangle]
extern "C" fn reactor_main(initial_rsp: usize) -> ! {
    let mut args = [""; 8];
    let argc = unsafe { read_exec_args(initial_rsp, &mut args) };
    let port = if argc >= 1 {
        parse_u64(args[0]).unwrap_or(8080) as u16
    } else {
        8080
    };
    let target_served = if argc >= 2 {
        parse_u64(args[1]).unwrap_or(3)
    } else {
        3
    };

    let listen_fd = sock_listen(port);
    if listen_fd < 0 {
        serial_write("reactor: listen failed=");
        serial_write_i64(listen_fd);
        serial_write("\n");
        exit(2);
    }
    serial_write("reactor: listening port=");
    serial_write_u64(u64::from(port));
    serial_write(" fd=");
    serial_write_i64(listen_fd);
    serial_write("\n");

    let client_bufs = unsafe { &mut *CLIENT_BUFS.0.get() };
    let resp_buf = unsafe { &mut *RESP_BUF.0.get() };
    let mut client_fds: [Option<i32>; MAX_CLIENTS] = [None; MAX_CLIENTS];
    let mut client_lens: [usize; MAX_CLIENTS] = [0; MAX_CLIENTS];
    let mut served = 0u64;
    let mut max_concurrent = 0usize;

    while served < target_served {
        let mut pfds = [PollFd {
            fd: -1,
            events: 0,
            revents: 0,
        }; 1 + MAX_CLIENTS];
        pfds[0] = PollFd {
            fd: listen_fd as i32,
            events: POLLIN,
            revents: 0,
        };
        let mut active_now = 0usize;
        for i in 0..MAX_CLIENTS {
            if let Some(cfd) = client_fds[i] {
                active_now += 1;
                pfds[1 + i] = PollFd {
                    fd: cfd,
                    events: POLLIN,
                    revents: 0,
                };
            }
        }
        if active_now > max_concurrent {
            max_concurrent = active_now;
        }

        let ready = poll(&mut pfds, 1000);
        if ready < 0 {
            serial_write("reactor: poll error=");
            serial_write_i64(ready);
            serial_write("\n");
            exit(3);
        }
        if ready == 0 {
            serial_write("reactor: poll timeout\n");
            exit(4);
        }

        // Accept all ready incoming TCP connections
        if pfds[0].revents & POLLIN != 0 {
            while let Some(free_slot) = client_fds.iter().position(Option::is_none) {
                let cfd = sock_accept(listen_fd as u64);
                if cfd < 0 {
                    break;
                }
                client_fds[free_slot] = Some(cfd as i32);
                client_lens[free_slot] = 0;
            }
        }

        // Service all readable client FDs via standard POSIX read/write/close
        for i in 0..MAX_CLIENTS {
            let Some(cfd) = client_fds[i] else {
                continue;
            };
            if pfds[1 + i].revents & (POLLIN | POLLHUP) == 0 {
                continue;
            }
            let base = i * 512;
            let len = client_lens[i];
            if len < 512 {
                let n = read(cfd as u64, &mut client_bufs[base + len..base + 512]);
                if n > 0 {
                    client_lens[i] += n as usize;
                } else if n == 0 {
                    let _ = close(cfd as u64);
                    client_fds[i] = None;
                    client_lens[i] = 0;
                    continue;
                }
            }
            let cur_len = client_lens[i];
            let req_slice = &client_bufs[base..base + cur_len];
            if req_slice.windows(4).any(|w| w == b"\r\n\r\n") {
                let req_str = core::str::from_utf8(req_slice).unwrap_or("");
                let path = req_str
                    .split("\r\n")
                    .next()
                    .and_then(|l| l.split(' ').nth(1))
                    .unwrap_or("/");

                // Format HTTP/1.0 200 OK echoing path + slot + irq count
                let mut body = [0u8; 160];
                let mut bpos = 0usize;
                append_bytes(
                    &mut body,
                    &mut bpos,
                    b"{\"reactor\":\"QianOS-R24\",\"path\":\"",
                );
                append_bytes(&mut body, &mut bpos, path.as_bytes());
                append_bytes(&mut body, &mut bpos, b"\",\"slot\":");
                append_u64(&mut body, &mut bpos, i as u64);
                append_bytes(&mut body, &mut bpos, b",\"irqs\":");
                append_u64(&mut body, &mut bpos, net_irq_count());
                append_bytes(&mut body, &mut bpos, b"}\n");

                let mut rpos = 0usize;
                append_bytes(
                    resp_buf,
                    &mut rpos,
                    b"HTTP/1.0 200 OK\r\nServer: QianOS-Reactor\r\nContent-Type: application/json\r\nContent-Length: ",
                );
                append_u64(resp_buf, &mut rpos, bpos as u64);
                append_bytes(resp_buf, &mut rpos, b"\r\nConnection: close\r\n\r\n");
                append_bytes(resp_buf, &mut rpos, &body[..bpos]);

                let _ = write(cfd as u64, &resp_buf[..rpos]);
                let _ = close(cfd as u64);
                client_fds[i] = None;
                client_lens[i] = 0;
                served += 1;

                serial_write("reactor: served req=");
                serial_write_u64(served);
                serial_write(" fd=");
                serial_write_i64(i64::from(cfd));
                serial_write(" path=");
                serial_write(path);
                serial_write(" irqs=");
                serial_write_u64(net_irq_count());
                serial_write("\n");
            }
        }
    }

    let _ = close(listen_fd as u64);
    let irqs = net_irq_count();
    serial_write("reactor: complete served=");
    serial_write_u64(served);
    serial_write(" max_concurrent=");
    serial_write_u64(max_concurrent as u64);
    serial_write(" pci_irqs=");
    serial_write_u64(irqs);
    serial_write("\n");
    let _ = set_output(240);
    exit(0)
}
