//! Lightweight Ethernet / ARP / IPv4 / ICMP / UDP kernel network stack over VirtIO-Net.
//!
//! Designed for QEMU user-mode networking (`10.0.2.15/24`, gateway `10.0.2.2`), protected by
//! its own `NET_STATE` spinlock independent of the global scheduler `RUNTIME` lock.

#![cfg_attr(not(test), allow(dead_code))]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::vec::Vec;

#[cfg(not(test))]
use crate::spin::SpinLock;
#[cfg(not(test))]
use crate::{interrupts, virtio_net, Serial};
#[cfg(not(test))]
use core::fmt::Write;

pub(crate) const LOCAL_IP: [u8; 4] = [10, 0, 2, 15];
pub(crate) const GATEWAY_IP: [u8; 4] = [10, 0, 2, 2];
#[cfg(not(test))]
pub(crate) const MAX_UDP_PAYLOAD: usize = 1024;
pub(crate) const MAX_HTTP_BODY: usize = 32 * 1024;
#[cfg(not(test))]
pub(crate) const MAX_HTTP_REQUEST: usize = 2048;
#[cfg(not(test))]
pub(crate) const MAX_HTTP_RESPONSE: usize = 32 * 1024;
const TCP_MSS: usize = 1440;

const ETH_HEADER_LEN: usize = 14;
const ARP_LEN: usize = 28;
const IPV4_HEADER_LEN: usize = 20;
const ICMP_HEADER_LEN: usize = 8;
const UDP_HEADER_LEN: usize = 8;
const TCP_HEADER_LEN: usize = 20;

const ETHERTYPE_IPV4: u16 = 0x0800;
const ETHERTYPE_ARP: u16 = 0x0806;
const IP_PROTO_ICMP: u8 = 1;
const IP_PROTO_TCP: u8 = 6;
const IP_PROTO_UDP: u8 = 17;

const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_RST: u8 = 0x04;
const TCP_PSH: u8 = 0x08;
const TCP_ACK: u8 = 0x10;
const TCP_WINDOW: u16 = 16384;

#[cfg(not(test))]
const BROADCAST_MAC: [u8; 6] = [0xff; 6];

#[cfg(not(test))]
const EIO: i64 = -5;
#[cfg(not(test))]
const EAGAIN: i64 = -11;
const EINVAL: i64 = -22;
#[cfg(not(test))]
const ETIMEDOUT: i64 = -110;

pub(crate) struct UdpDatagram {
    pub(crate) src_ip: [u8; 4],
    pub(crate) src_port: u16,
    pub(crate) dst_port: u16,
    pub(crate) payload: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TcpState {
    Listen,
    SynSent,
    SynRcvd,
    Established,
    FinWait1,
    FinWait2,
    Closed,
    Reset,
}

/// RFC 5681 TCP Sliding Window & AIMD Congestion Control state.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TcpCongestion {
    pub(crate) cwnd: usize,
    pub(crate) ssthresh: usize,
    pub(crate) dup_acks: u8,
    pub(crate) last_ack: u32,
    pub(crate) retransmits: u32,
}

impl TcpCongestion {
    pub(crate) const fn new(initial_ack: u32) -> Self {
        Self {
            cwnd: TCP_MSS * 2,
            ssthresh: TCP_MSS * 8,
            dup_acks: 0,
            last_ack: initial_ack,
            retransmits: 0,
        }
    }

    /// Process an incoming ACK number; returns `true` when 3 duplicate ACKs trigger Fast Retransmit.
    pub(crate) fn on_ack(&mut self, ack: u32) -> bool {
        if ack == self.last_ack {
            self.dup_acks = self.dup_acks.saturating_add(1);
            if self.dup_acks == 3 {
                self.ssthresh = (self.cwnd / 2).max(TCP_MSS * 2);
                self.cwnd = self.ssthresh;
                self.retransmits = self.retransmits.saturating_add(1);
                return true;
            }
            return false;
        }
        self.last_ack = ack;
        self.dup_acks = 0;
        if self.cwnd < self.ssthresh {
            self.cwnd = (self.cwnd + TCP_MSS).min(TCP_MSS * 16);
        } else {
            let inc = (TCP_MSS * TCP_MSS / self.cwnd.max(TCP_MSS)).max(1);
            self.cwnd = (self.cwnd + inc).min(TCP_MSS * 16);
        }
        false
    }

    pub(crate) fn window_segments(&self) -> usize {
        (self.cwnd / TCP_MSS).clamp(1, 8)
    }
}

const TCP_POOL_CAP: usize = 6;

pub(crate) struct TcpConn {
    local_port: u16,
    remote_ip: [u8; 4],
    remote_port: u16,
    dst_mac: [u8; 6],
    state: TcpState,
    server_mode: bool,
    peer_fin: bool,
    parent_listen: Option<usize>,
    accepted: bool,
    snd_una: u32,
    snd_nxt: u32,
    rcv_nxt: u32,
    rx_buf: Vec<u8>,
}

pub(crate) struct NetStack {
    arp_ip: Option<[u8; 4]>,
    arp_mac: [u8; 6],
    ip_id: u16,
    ephemeral_port: u16,
    icmp_reply_seq: Option<(u16, [u8; 4])>,
    udp_queue: VecDeque<UdpDatagram>,
    tcp: Option<TcpConn>,
    tcp_pool: [Option<TcpConn>; TCP_POOL_CAP],
}

impl NetStack {
    pub(crate) const fn new() -> Self {
        Self {
            arp_ip: None,
            arp_mac: [0; 6],
            ip_id: 1,
            ephemeral_port: 42000,
            icmp_reply_seq: None,
            udp_queue: VecDeque::new(),
            tcp: None,
            tcp_pool: [const { None }; TCP_POOL_CAP],
        }
    }

    pub(crate) fn next_ephemeral_port(&mut self) -> u16 {
        let p = self.ephemeral_port;
        self.ephemeral_port = if p >= 60000 { 42000 } else { p + 1 };
        p
    }

    pub(crate) fn next_ip_id(&mut self) -> u16 {
        let id = self.ip_id;
        self.ip_id = self.ip_id.wrapping_add(1);
        id
    }

    pub(crate) fn cached_mac(&self, ip: [u8; 4]) -> Option<[u8; 6]> {
        (self.arp_ip == Some(ip)).then_some(self.arp_mac)
    }

    pub(crate) fn ingest_frame(&mut self, local_mac: [u8; 6], frame: &[u8]) -> Option<Vec<u8>> {
        if frame.len() < ETH_HEADER_LEN {
            return None;
        }
        let mut eth_src_mac = [0u8; 6];
        eth_src_mac.copy_from_slice(&frame[6..12]);
        let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
        let payload = &frame[ETH_HEADER_LEN..];
        match ethertype {
            ETHERTYPE_ARP => self.handle_arp(local_mac, payload),
            ETHERTYPE_IPV4 => self.handle_ipv4(local_mac, eth_src_mac, payload),
            _ => None,
        }
    }

    fn handle_arp(&mut self, local_mac: [u8; 6], arp: &[u8]) -> Option<Vec<u8>> {
        if arp.len() < ARP_LEN {
            return None;
        }
        let op = u16::from_be_bytes([arp[6], arp[7]]);
        let mut sender_mac = [0u8; 6];
        sender_mac.copy_from_slice(&arp[8..14]);
        let mut sender_ip = [0u8; 4];
        sender_ip.copy_from_slice(&arp[14..18]);
        let mut target_ip = [0u8; 4];
        target_ip.copy_from_slice(&arp[24..28]);

        if op == 2 && target_ip == LOCAL_IP {
            // ARP Reply
            self.arp_ip = Some(sender_ip);
            self.arp_mac = sender_mac;
            #[cfg(not(test))]
            writeln!(
                Serial,
                "net: arp resolved ip={}.{}.{}.{} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                sender_ip[0],
                sender_ip[1],
                sender_ip[2],
                sender_ip[3],
                sender_mac[0],
                sender_mac[1],
                sender_mac[2],
                sender_mac[3],
                sender_mac[4],
                sender_mac[5]
            )
            .ok();
            return None;
        }
        if op == 1 && target_ip == LOCAL_IP {
            // ARP Request for our IP -> craft ARP Reply
            self.arp_ip = Some(sender_ip);
            self.arp_mac = sender_mac;
            return Some(build_arp_frame(
                local_mac, sender_mac, 2, LOCAL_IP, sender_ip,
            ));
        }
        None
    }

    fn handle_ipv4(
        &mut self,
        local_mac: [u8; 6],
        eth_src_mac: [u8; 6],
        ip: &[u8],
    ) -> Option<Vec<u8>> {
        if ip.len() < IPV4_HEADER_LEN || (ip[0] >> 4) != 4 {
            return None;
        }
        let ihl = usize::from(ip[0] & 0x0f) * 4;
        if ihl < IPV4_HEADER_LEN || ip.len() < ihl {
            return None;
        }
        let total_len = usize::from(u16::from_be_bytes([ip[2], ip[3]]));
        if total_len < ihl || total_len > ip.len() {
            return None;
        }
        if internet_checksum(&ip[..ihl]) != 0 {
            return None;
        }
        let proto = ip[9];
        let mut src_ip = [0u8; 4];
        src_ip.copy_from_slice(&ip[12..16]);
        let mut dst_ip = [0u8; 4];
        dst_ip.copy_from_slice(&ip[16..20]);
        if dst_ip != LOCAL_IP {
            return None;
        }
        let body = &ip[ihl..total_len];
        match proto {
            IP_PROTO_ICMP => self.handle_icmp(local_mac, src_ip, body),
            IP_PROTO_TCP => self.handle_tcp(local_mac, eth_src_mac, src_ip, body),
            IP_PROTO_UDP => {
                self.handle_udp(src_ip, body);
                None
            }
            _ => None,
        }
    }

    fn handle_icmp(&mut self, local_mac: [u8; 6], src_ip: [u8; 4], icmp: &[u8]) -> Option<Vec<u8>> {
        if icmp.len() < ICMP_HEADER_LEN || internet_checksum(icmp) != 0 {
            return None;
        }
        let icmp_type = icmp[0];
        let id = u16::from_be_bytes([icmp[4], icmp[5]]);
        let seq = u16::from_be_bytes([icmp[6], icmp[7]]);
        if icmp_type == 0 {
            // Echo Reply
            self.icmp_reply_seq = Some((seq, src_ip));
            #[cfg(not(test))]
            writeln!(
                Serial,
                "net: icmp rx type=echo-reply src={}.{}.{}.{} id={id:#x} seq={seq} len={}",
                src_ip[0],
                src_ip[1],
                src_ip[2],
                src_ip[3],
                icmp.len()
            )
            .ok();
            return None;
        }
        if icmp_type == 8 {
            // Echo Request -> send Echo Reply if peer MAC is cached
            let dst_mac = self.cached_mac(src_ip)?;
            let ip_id = self.next_ip_id();
            return Some(build_icmp_frame(
                local_mac,
                dst_mac,
                LOCAL_IP,
                src_ip,
                ip_id,
                0,
                id,
                seq,
                &icmp[ICMP_HEADER_LEN..],
            ));
        }
        None
    }

    fn handle_tcp(
        &mut self,
        local_mac: [u8; 6],
        eth_src_mac: [u8; 6],
        src_ip: [u8; 4],
        tcp: &[u8],
    ) -> Option<Vec<u8>> {
        if tcp.len() < TCP_HEADER_LEN {
            return None;
        }
        let data_off = usize::from(tcp[12] >> 4) * 4;
        if data_off < TCP_HEADER_LEN || data_off > tcp.len() {
            return None;
        }
        if transport_checksum(src_ip, LOCAL_IP, IP_PROTO_TCP, tcp) != 0 {
            return None;
        }
        let src_port = u16::from_be_bytes([tcp[0], tcp[1]]);
        let dst_port = u16::from_be_bytes([tcp[2], tcp[3]]);
        let seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
        let ack = u32::from_be_bytes([tcp[8], tcp[9], tcp[10], tcp[11]]);
        let flags = tcp[13];
        let payload = &tcp[data_off..];

        let ip_id = self.next_ip_id();
        // 1. Legacy single-connection slot (R20/R21/R22 client & server).
        if let Some(conn) = self.tcp.as_mut() {
            if conn.local_port == dst_port
                && (conn.state == TcpState::Listen
                    || (conn.remote_ip == src_ip && conn.remote_port == src_port))
            {
                return Self::step_tcp_conn(
                    conn,
                    local_mac,
                    eth_src_mac,
                    src_ip,
                    src_port,
                    dst_port,
                    seq,
                    ack,
                    flags,
                    payload,
                    ip_id,
                );
            }
        }

        // 2. Multi-connection TCP pool (R24 Reactor): match established/handshaking socket first.
        for conn in self.tcp_pool.iter_mut().flatten() {
            if conn.state != TcpState::Listen
                && conn.local_port == dst_port
                && conn.remote_ip == src_ip
                && conn.remote_port == src_port
            {
                return Self::step_tcp_conn(
                    conn,
                    local_mac,
                    eth_src_mac,
                    src_ip,
                    src_port,
                    dst_port,
                    seq,
                    ack,
                    flags,
                    payload,
                    ip_id,
                );
            }
        }

        // 3. New passive-open SYN matching a listening socket in `tcp_pool` -> spawn child slot.
        if flags & TCP_SYN != 0 && flags & TCP_ACK == 0 {
            let listen_id = self.tcp_pool.iter().position(|slot| {
                slot.as_ref()
                    .is_some_and(|c| c.state == TcpState::Listen && c.local_port == dst_port)
            })?;
            let child_id = self.tcp_pool.iter().position(Option::is_none)?;
            let server_isn = 0x724e_0000u32.wrapping_add(u32::from(self.next_ephemeral_port()));
            let rcv_nxt = seq.wrapping_add(1);
            self.tcp_pool[child_id] = Some(TcpConn {
                local_port: dst_port,
                remote_ip: src_ip,
                remote_port: src_port,
                dst_mac: eth_src_mac,
                state: TcpState::SynRcvd,
                server_mode: true,
                peer_fin: false,
                parent_listen: Some(listen_id),
                accepted: false,
                snd_una: server_isn,
                snd_nxt: server_isn.wrapping_add(1),
                rcv_nxt,
                rx_buf: Vec::new(),
            });
            #[cfg(not(test))]
            writeln!(
                Serial,
                "net: sock syn id={child_id} listen={listen_id} src={}.{}.{}.{}:{src_port} dst=10.0.2.15:{dst_port} state=SYN_RCVD",
                src_ip[0], src_ip[1], src_ip[2], src_ip[3]
            )
            .ok();
            return Some(build_tcp_frame(
                local_mac,
                eth_src_mac,
                LOCAL_IP,
                src_ip,
                ip_id,
                dst_port,
                src_port,
                server_isn,
                rcv_nxt,
                TCP_SYN | TCP_ACK,
                &[],
            ));
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn step_tcp_conn(
        conn: &mut TcpConn,
        local_mac: [u8; 6],
        eth_src_mac: [u8; 6],
        src_ip: [u8; 4],
        src_port: u16,
        dst_port: u16,
        seq: u32,
        ack: u32,
        flags: u8,
        payload: &[u8],
        ip_id: u16,
    ) -> Option<Vec<u8>> {
        if conn.local_port != dst_port {
            return None;
        }

        if conn.state == TcpState::Listen {
            if flags & TCP_SYN != 0 && flags & TCP_ACK == 0 {
                let server_isn = conn.snd_una;
                conn.remote_ip = src_ip;
                conn.remote_port = src_port;
                conn.dst_mac = eth_src_mac;
                conn.rcv_nxt = seq.wrapping_add(1);
                conn.snd_nxt = server_isn.wrapping_add(1);
                conn.state = TcpState::SynRcvd;
                #[cfg(not(test))]
                writeln!(
                    Serial,
                    "net: tcp-srv rx flags=SYN seq={seq} src={}.{}.{}.{}:{src_port} dst=10.0.2.15:{dst_port} state=SYN_RCVD",
                    src_ip[0], src_ip[1], src_ip[2], src_ip[3]
                )
                .ok();
                #[cfg(not(test))]
                writeln!(
                    Serial,
                    "net: tcp-srv tx flags=SYN|ACK seq={server_isn} ack={} state=SYN_RCVD",
                    conn.rcv_nxt
                )
                .ok();
                return Some(build_tcp_frame(
                    local_mac,
                    conn.dst_mac,
                    LOCAL_IP,
                    conn.remote_ip,
                    ip_id,
                    conn.local_port,
                    conn.remote_port,
                    server_isn,
                    conn.rcv_nxt,
                    TCP_SYN | TCP_ACK,
                    &[],
                ));
            }
            return None;
        }

        if conn.remote_ip != src_ip || conn.remote_port != src_port {
            return None;
        }

        if flags & TCP_RST != 0 {
            conn.state = TcpState::Reset;
            #[cfg(not(test))]
            writeln!(
                Serial,
                "net: {} rx flags=RST seq={seq} ack={ack} state=RESET",
                if conn.server_mode { "tcp-srv" } else { "tcp" }
            )
            .ok();
            return None;
        }

        if flags & TCP_ACK != 0 {
            let adv = ack.wrapping_sub(conn.snd_una) as i32;
            let rem = conn.snd_nxt.wrapping_sub(ack) as i32;
            if adv > 0 && rem >= 0 {
                conn.snd_una = ack;
            }
        }

        match conn.state {
            TcpState::Listen => None,
            TcpState::SynSent => {
                if flags & (TCP_SYN | TCP_ACK) == (TCP_SYN | TCP_ACK) && ack == conn.snd_nxt {
                    conn.rcv_nxt = seq.wrapping_add(1);
                    conn.snd_una = ack;
                    conn.state = TcpState::Established;
                    #[cfg(not(test))]
                    writeln!(
                        Serial,
                        "net: tcp rx flags=SYN|ACK seq={seq} ack={ack} state=ESTABLISHED"
                    )
                    .ok();
                    #[cfg(not(test))]
                    writeln!(
                        Serial,
                        "net: tcp tx flags=ACK seq={} ack={} len=0 state=ESTABLISHED",
                        conn.snd_nxt, conn.rcv_nxt
                    )
                    .ok();
                    return Some(build_tcp_frame(
                        local_mac,
                        conn.dst_mac,
                        LOCAL_IP,
                        conn.remote_ip,
                        ip_id,
                        conn.local_port,
                        conn.remote_port,
                        conn.snd_nxt,
                        conn.rcv_nxt,
                        TCP_ACK,
                        &[],
                    ));
                }
                None
            }
            TcpState::SynRcvd => {
                if flags & TCP_SYN != 0 && flags & TCP_ACK == 0 {
                    // Retransmitted SYN: re-send SYN|ACK
                    let server_isn = conn.snd_nxt.wrapping_sub(1);
                    return Some(build_tcp_frame(
                        local_mac,
                        conn.dst_mac,
                        LOCAL_IP,
                        conn.remote_ip,
                        ip_id,
                        conn.local_port,
                        conn.remote_port,
                        server_isn,
                        conn.rcv_nxt,
                        TCP_SYN | TCP_ACK,
                        &[],
                    ));
                }
                if flags & TCP_ACK != 0 && ack == conn.snd_nxt {
                    conn.snd_una = ack;
                    conn.state = TcpState::Established;
                    #[cfg(not(test))]
                    writeln!(
                        Serial,
                        "net: tcp-srv rx flags=ACK seq={seq} ack={ack} state=ESTABLISHED"
                    )
                    .ok();
                    if !payload.is_empty() && seq == conn.rcv_nxt {
                        let space = (MAX_HTTP_BODY + 2048).saturating_sub(conn.rx_buf.len());
                        let take = payload.len().min(space);
                        conn.rx_buf.extend_from_slice(&payload[..take]);
                        conn.rcv_nxt = conn.rcv_nxt.wrapping_add(payload.len() as u32);
                        #[cfg(not(test))]
                        writeln!(
                            Serial,
                            "net: tcp-srv rx flags=PSH|ACK seq={seq} ack={ack} len={} total={}",
                            payload.len(),
                            conn.rx_buf.len()
                        )
                        .ok();
                        return Some(build_tcp_frame(
                            local_mac,
                            conn.dst_mac,
                            LOCAL_IP,
                            conn.remote_ip,
                            ip_id,
                            conn.local_port,
                            conn.remote_port,
                            conn.snd_nxt,
                            conn.rcv_nxt,
                            TCP_ACK,
                            &[],
                        ));
                    }
                }
                None
            }
            TcpState::Established => {
                let mut need_ack = false;
                if !payload.is_empty() {
                    let ahead = conn.rcv_nxt.wrapping_sub(seq) as i32;
                    if ahead >= 0 && (ahead as usize) < payload.len() {
                        let fresh = &payload[ahead as usize..];
                        let space = (MAX_HTTP_BODY + 2048).saturating_sub(conn.rx_buf.len());
                        let take = fresh.len().min(space);
                        conn.rx_buf.extend_from_slice(&fresh[..take]);
                        conn.rcv_nxt = conn.rcv_nxt.wrapping_add(fresh.len() as u32);
                        need_ack = true;
                        #[cfg(not(test))]
                        writeln!(
                            Serial,
                            "net: {} rx flags=PSH|ACK seq={seq} ack={ack} len={} total={}",
                            if conn.server_mode { "tcp-srv" } else { "tcp" },
                            fresh.len(),
                            conn.rx_buf.len()
                        )
                        .ok();
                    } else if ahead >= payload.len() as i32 || ahead < 0 {
                        // Retransmitted or out-of-order segment; send (dup-)ACK so peer recovers fast.
                        need_ack = true;
                    }
                }
                if flags & TCP_FIN != 0 && seq.wrapping_add(payload.len() as u32) == conn.rcv_nxt {
                    conn.rcv_nxt = conn.rcv_nxt.wrapping_add(1);
                    conn.peer_fin = true;
                    if conn.server_mode {
                        // Client half-closed after request; ACK FIN and stay Established until server responds.
                        return Some(build_tcp_frame(
                            local_mac,
                            conn.dst_mac,
                            LOCAL_IP,
                            conn.remote_ip,
                            ip_id,
                            conn.local_port,
                            conn.remote_port,
                            conn.snd_nxt,
                            conn.rcv_nxt,
                            TCP_ACK,
                            &[],
                        ));
                    }
                    let fin_seq = conn.snd_nxt;
                    conn.snd_nxt = conn.snd_nxt.wrapping_add(1);
                    conn.state = TcpState::Closed;
                    #[cfg(not(test))]
                    writeln!(
                        Serial,
                        "net: tcp rx flags=FIN|ACK seq={seq} ack={ack} state=CLOSED"
                    )
                    .ok();
                    #[cfg(not(test))]
                    writeln!(
                        Serial,
                        "net: tcp tx flags=FIN|ACK seq={fin_seq} ack={} len=0 state=CLOSED",
                        conn.rcv_nxt
                    )
                    .ok();
                    return Some(build_tcp_frame(
                        local_mac,
                        conn.dst_mac,
                        LOCAL_IP,
                        conn.remote_ip,
                        ip_id,
                        conn.local_port,
                        conn.remote_port,
                        fin_seq,
                        conn.rcv_nxt,
                        TCP_FIN | TCP_ACK,
                        &[],
                    ));
                }
                if need_ack {
                    #[cfg(not(test))]
                    writeln!(
                        Serial,
                        "net: {} tx flags=ACK seq={} ack={} len=0 state=ESTABLISHED",
                        if conn.server_mode { "tcp-srv" } else { "tcp" },
                        conn.snd_nxt,
                        conn.rcv_nxt
                    )
                    .ok();
                    return Some(build_tcp_frame(
                        local_mac,
                        conn.dst_mac,
                        LOCAL_IP,
                        conn.remote_ip,
                        ip_id,
                        conn.local_port,
                        conn.remote_port,
                        conn.snd_nxt,
                        conn.rcv_nxt,
                        TCP_ACK,
                        &[],
                    ));
                }
                None
            }
            TcpState::FinWait1 => {
                let fin_acked = conn.snd_una == conn.snd_nxt;
                if flags & TCP_FIN != 0 && seq == conn.rcv_nxt {
                    conn.rcv_nxt = conn.rcv_nxt.wrapping_add(1);
                    conn.state = TcpState::Closed;
                    #[cfg(not(test))]
                    writeln!(
                        Serial,
                        "net: tcp-srv rx flags=FIN|ACK seq={seq} ack={ack} state=CLOSED"
                    )
                    .ok();
                    #[cfg(not(test))]
                    writeln!(
                        Serial,
                        "net: tcp-srv tx flags=ACK seq={} ack={} len=0 state=CLOSED",
                        conn.snd_nxt, conn.rcv_nxt
                    )
                    .ok();
                    return Some(build_tcp_frame(
                        local_mac,
                        conn.dst_mac,
                        LOCAL_IP,
                        conn.remote_ip,
                        ip_id,
                        conn.local_port,
                        conn.remote_port,
                        conn.snd_nxt,
                        conn.rcv_nxt,
                        TCP_ACK,
                        &[],
                    ));
                }
                if fin_acked {
                    conn.state = TcpState::FinWait2;
                    #[cfg(not(test))]
                    writeln!(
                        Serial,
                        "net: tcp-srv rx flags=ACK seq={seq} ack={ack} state=FIN_WAIT_2"
                    )
                    .ok();
                }
                None
            }
            TcpState::FinWait2 => {
                if flags & TCP_FIN != 0 && seq == conn.rcv_nxt {
                    conn.rcv_nxt = conn.rcv_nxt.wrapping_add(1);
                    conn.state = TcpState::Closed;
                    #[cfg(not(test))]
                    writeln!(
                        Serial,
                        "net: tcp-srv rx flags=FIN|ACK seq={seq} ack={ack} state=CLOSED"
                    )
                    .ok();
                    #[cfg(not(test))]
                    writeln!(
                        Serial,
                        "net: tcp-srv tx flags=ACK seq={} ack={} len=0 state=CLOSED",
                        conn.snd_nxt, conn.rcv_nxt
                    )
                    .ok();
                    return Some(build_tcp_frame(
                        local_mac,
                        conn.dst_mac,
                        LOCAL_IP,
                        conn.remote_ip,
                        ip_id,
                        conn.local_port,
                        conn.remote_port,
                        conn.snd_nxt,
                        conn.rcv_nxt,
                        TCP_ACK,
                        &[],
                    ));
                }
                None
            }
            TcpState::Closed | TcpState::Reset => None,
        }
    }

    fn handle_udp(&mut self, src_ip: [u8; 4], udp: &[u8]) {
        if udp.len() < UDP_HEADER_LEN {
            return;
        }
        let src_port = u16::from_be_bytes([udp[0], udp[1]]);
        let dst_port = u16::from_be_bytes([udp[2], udp[3]]);
        let udp_len = usize::from(u16::from_be_bytes([udp[4], udp[5]]));
        if udp_len < UDP_HEADER_LEN || udp_len > udp.len() {
            return;
        }
        let payload = udp[UDP_HEADER_LEN..udp_len].to_vec();
        #[cfg(not(test))]
        writeln!(
            Serial,
            "net: udp rx src={}.{}.{}.{}:{src_port} dst={}.{}.{}.{}:{dst_port} len={}",
            src_ip[0],
            src_ip[1],
            src_ip[2],
            src_ip[3],
            LOCAL_IP[0],
            LOCAL_IP[1],
            LOCAL_IP[2],
            LOCAL_IP[3],
            payload.len()
        )
        .ok();
        if self.udp_queue.len() >= 16 {
            self.udp_queue.pop_front();
        }
        self.udp_queue.push_back(UdpDatagram {
            src_ip,
            src_port,
            dst_port,
            payload,
        });
    }

    pub(crate) fn pop_udp(&mut self, local_port: u16) -> Option<UdpDatagram> {
        let pos = self
            .udp_queue
            .iter()
            .position(|d| local_port == 0 || d.dst_port == local_port)?;
        self.udp_queue.remove(pos)
    }
}

pub(crate) fn build_arp_frame(
    src_mac: [u8; 6],
    dst_mac: [u8; 6],
    op: u16,
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
) -> Vec<u8> {
    let mut frame = Vec::with_capacity(ETH_HEADER_LEN + ARP_LEN);
    frame.extend_from_slice(&dst_mac);
    frame.extend_from_slice(&src_mac);
    frame.extend_from_slice(&ETHERTYPE_ARP.to_be_bytes());

    frame.extend_from_slice(&1u16.to_be_bytes()); // Ethernet
    frame.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
    frame.push(6); // hw len
    frame.push(4); // proto len
    frame.extend_from_slice(&op.to_be_bytes());
    frame.extend_from_slice(&src_mac);
    frame.extend_from_slice(&src_ip);
    frame.extend_from_slice(&(if op == 1 { [0u8; 6] } else { dst_mac }));
    frame.extend_from_slice(&dst_ip);
    frame
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_icmp_frame(
    src_mac: [u8; 6],
    dst_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    ip_id: u16,
    icmp_type: u8,
    icmp_id: u16,
    icmp_seq: u16,
    data: &[u8],
) -> Vec<u8> {
    let mut icmp = Vec::with_capacity(ICMP_HEADER_LEN + data.len());
    icmp.push(icmp_type);
    icmp.push(0); // code
    icmp.extend_from_slice(&[0, 0]); // checksum placeholder
    icmp.extend_from_slice(&icmp_id.to_be_bytes());
    icmp.extend_from_slice(&icmp_seq.to_be_bytes());
    icmp.extend_from_slice(data);
    let csum = internet_checksum(&icmp);
    icmp[2..4].copy_from_slice(&csum.to_be_bytes());
    build_ipv4_frame(
        src_mac,
        dst_mac,
        src_ip,
        dst_ip,
        ip_id,
        IP_PROTO_ICMP,
        &icmp,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_udp_frame(
    src_mac: [u8; 6],
    dst_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    ip_id: u16,
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> Vec<u8> {
    let udp_len = (UDP_HEADER_LEN + payload.len()) as u16;
    let mut udp = Vec::with_capacity(usize::from(udp_len));
    udp.extend_from_slice(&src_port.to_be_bytes());
    udp.extend_from_slice(&dst_port.to_be_bytes());
    udp.extend_from_slice(&udp_len.to_be_bytes());
    udp.extend_from_slice(&[0, 0]); // checksum placeholder
    udp.extend_from_slice(payload);

    let csum = udp_checksum(src_ip, dst_ip, &udp);
    udp[6..8].copy_from_slice(&csum.to_be_bytes());
    build_ipv4_frame(src_mac, dst_mac, src_ip, dst_ip, ip_id, IP_PROTO_UDP, &udp)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_tcp_frame(
    src_mac: [u8; 6],
    dst_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    ip_id: u16,
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    payload: &[u8],
) -> Vec<u8> {
    let mut tcp = Vec::with_capacity(TCP_HEADER_LEN + payload.len());
    tcp.extend_from_slice(&src_port.to_be_bytes());
    tcp.extend_from_slice(&dst_port.to_be_bytes());
    tcp.extend_from_slice(&seq.to_be_bytes());
    tcp.extend_from_slice(&ack.to_be_bytes());
    tcp.push(0x50); // 20-byte header
    tcp.push(flags);
    tcp.extend_from_slice(&TCP_WINDOW.to_be_bytes());
    tcp.extend_from_slice(&[0, 0]); // checksum placeholder
    tcp.extend_from_slice(&[0, 0]); // urgent pointer
    tcp.extend_from_slice(payload);
    let csum = transport_checksum(src_ip, dst_ip, IP_PROTO_TCP, &tcp);
    tcp[16..18].copy_from_slice(&csum.to_be_bytes());
    build_ipv4_frame(src_mac, dst_mac, src_ip, dst_ip, ip_id, IP_PROTO_TCP, &tcp)
}

pub(crate) fn parse_http_response(raw: &[u8]) -> Option<(u16, &[u8])> {
    let header_end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let header = core::str::from_utf8(&raw[..header_end]).ok()?;
    let status_line = header.lines().next()?;
    let mut parts = status_line.split_ascii_whitespace();
    let proto = parts.next()?;
    if !proto.starts_with("HTTP/1.") {
        return None;
    }
    let code: u16 = parts.next()?.parse().ok()?;
    Some((code, &raw[header_end + 4..]))
}

fn build_ipv4_frame(
    src_mac: [u8; 6],
    dst_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    ip_id: u16,
    proto: u8,
    body: &[u8],
) -> Vec<u8> {
    let total_len = (IPV4_HEADER_LEN + body.len()) as u16;
    let mut ip = [0u8; IPV4_HEADER_LEN];
    ip[0] = 0x45;
    ip[2..4].copy_from_slice(&total_len.to_be_bytes());
    ip[4..6].copy_from_slice(&ip_id.to_be_bytes());
    ip[6..8].copy_from_slice(&0x4000u16.to_be_bytes()); // DF
    ip[8] = 64; // TTL
    ip[9] = proto;
    ip[12..16].copy_from_slice(&src_ip);
    ip[16..20].copy_from_slice(&dst_ip);
    let csum = internet_checksum(&ip);
    ip[10..12].copy_from_slice(&csum.to_be_bytes());

    let mut frame = Vec::with_capacity(ETH_HEADER_LEN + IPV4_HEADER_LEN + body.len());
    frame.extend_from_slice(&dst_mac);
    frame.extend_from_slice(&src_mac);
    frame.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
    frame.extend_from_slice(&ip);
    frame.extend_from_slice(body);
    frame
}

pub(crate) fn internet_checksum(data: &[u8]) -> u16 {
    let mut sum = 0u32;
    let mut i = 0;
    while i + 1 < data.len() {
        sum += u32::from(u16::from_be_bytes([data[i], data[i + 1]]));
        i += 2;
    }
    if i < data.len() {
        sum += u32::from(data[i]) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

fn transport_checksum(src_ip: [u8; 4], dst_ip: [u8; 4], proto: u8, segment: &[u8]) -> u16 {
    let mut sum = 0u32;
    sum += u32::from(u16::from_be_bytes([src_ip[0], src_ip[1]]));
    sum += u32::from(u16::from_be_bytes([src_ip[2], src_ip[3]]));
    sum += u32::from(u16::from_be_bytes([dst_ip[0], dst_ip[1]]));
    sum += u32::from(u16::from_be_bytes([dst_ip[2], dst_ip[3]]));
    sum += u32::from(proto);
    sum += segment.len() as u32;
    let mut i = 0;
    while i + 1 < segment.len() {
        sum += u32::from(u16::from_be_bytes([segment[i], segment[i + 1]]));
        i += 2;
    }
    if i < segment.len() {
        sum += u32::from(segment[i]) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

fn udp_checksum(src_ip: [u8; 4], dst_ip: [u8; 4], udp: &[u8]) -> u16 {
    let res = transport_checksum(src_ip, dst_ip, IP_PROTO_UDP, udp);
    if res == 0 {
        0xffff
    } else {
        res
    }
}

#[cfg(not(test))]
static NET_STATE: SpinLock<NetStack> = SpinLock::new(NetStack::new());

#[cfg(not(test))]
fn drain_rx(stack: &mut NetStack, local_mac: [u8; 6]) -> Result<(), i64> {
    let mut buf = [0u8; virtio_net::MAX_FRAME_LEN];
    while let Some(len) = virtio_net::poll_rx_frame(&mut buf)? {
        if let Some(reply) = stack.ingest_frame(local_mac, &buf[..len]) {
            virtio_net::send_frame(&reply)?;
        }
    }
    Ok(())
}

#[cfg(not(test))]
fn resolve_next_hop(
    stack: &mut NetStack,
    local_mac: [u8; 6],
    dst_ip: [u8; 4],
) -> Result<[u8; 6], i64> {
    let next_hop = if dst_ip[0] == 10 && dst_ip[1] == 0 && dst_ip[2] == 2 {
        dst_ip
    } else {
        GATEWAY_IP
    };
    if let Some(mac) = stack.cached_mac(next_hop) {
        return Ok(mac);
    }
    let req = build_arp_frame(local_mac, BROADCAST_MAC, 1, LOCAL_IP, next_hop);
    writeln!(
        Serial,
        "net: arp tx who-has {}.{}.{}.{} tell {}.{}.{}.{}",
        next_hop[0],
        next_hop[1],
        next_hop[2],
        next_hop[3],
        LOCAL_IP[0],
        LOCAL_IP[1],
        LOCAL_IP[2],
        LOCAL_IP[3]
    )
    .ok();
    virtio_net::send_frame(&req)?;

    let deadline = interrupts::ticks() + 200;
    while interrupts::ticks() < deadline {
        drain_rx(stack, local_mac)?;
        if let Some(mac) = stack.cached_mac(next_hop) {
            return Ok(mac);
        }
        core::hint::spin_loop();
    }
    Err(ETIMEDOUT)
}

/// Syscall 64 (`SYS_NET_INFO`): probe VirtIO-Net and return local IPv4 as big-endian u32.
#[cfg(not(test))]
pub(crate) fn info() -> Result<i64, i64> {
    let _mac = virtio_net::mac_address()?;
    Ok(i64::from(u32::from_be_bytes(LOCAL_IP)))
}

/// Syscall 65 (`SYS_NET_PING`): ARP-resolve and send an ICMP Echo Request, wait for Echo Reply.
#[cfg(not(test))]
pub(crate) fn ping(dst_ip_be: u32, seq: u16) -> Result<i64, i64> {
    let dst_ip = dst_ip_be.to_be_bytes();
    let local_mac = virtio_net::mac_address()?;
    let mut stack = NET_STATE.lock();
    let dst_mac = resolve_next_hop(&mut stack, local_mac, dst_ip)?;
    stack.icmp_reply_seq = None;
    let ip_id = stack.next_ip_id();
    let payload = b"QIANOS-PING-R18";
    let frame = build_icmp_frame(
        local_mac, dst_mac, LOCAL_IP, dst_ip, ip_id, 8, 0x514e, seq, payload,
    );
    let start = interrupts::ticks();
    writeln!(
        Serial,
        "net: icmp tx type=echo-request dst={}.{}.{}.{} id=0x514e seq={seq} len={}",
        dst_ip[0],
        dst_ip[1],
        dst_ip[2],
        dst_ip[3],
        ICMP_HEADER_LEN + payload.len()
    )
    .ok();
    virtio_net::send_frame(&frame)?;

    let deadline = start + 250;
    while interrupts::ticks() < deadline {
        drain_rx(&mut stack, local_mac)?;
        if stack.icmp_reply_seq == Some((seq, dst_ip)) {
            let rtt = interrupts::ticks().saturating_sub(start);
            return Ok(rtt as i64);
        }
        core::hint::spin_loop();
    }
    Err(ETIMEDOUT)
}

/// Syscall 66 (`SYS_NET_UDP_SEND`): send a UDP datagram to `dst_ip:dst_port` from `src_port`.
#[cfg(not(test))]
pub(crate) fn udp_send(
    dst_ip_be: u32,
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> Result<usize, i64> {
    if payload.len() > MAX_UDP_PAYLOAD || dst_port == 0 {
        return Err(EINVAL);
    }
    let dst_ip = dst_ip_be.to_be_bytes();
    let local_mac = virtio_net::mac_address()?;
    let mut stack = NET_STATE.lock();
    let dst_mac = resolve_next_hop(&mut stack, local_mac, dst_ip)?;
    let ip_id = stack.next_ip_id();
    let frame = build_udp_frame(
        local_mac, dst_mac, LOCAL_IP, dst_ip, ip_id, src_port, dst_port, payload,
    );
    writeln!(
        Serial,
        "net: udp tx src={}.{}.{}.{}:{src_port} dst={}.{}.{}.{}:{dst_port} len={}",
        LOCAL_IP[0],
        LOCAL_IP[1],
        LOCAL_IP[2],
        LOCAL_IP[3],
        dst_ip[0],
        dst_ip[1],
        dst_ip[2],
        dst_ip[3],
        payload.len()
    )
    .ok();
    virtio_net::send_frame(&frame)?;
    Ok(payload.len())
}

/// Syscall 67 (`SYS_NET_UDP_RECV`): receive a UDP datagram matching `local_port` (with bounded poll wait).
#[cfg(not(test))]
pub(crate) fn udp_recv(local_port: u16, out: &mut [u8], timeout_ticks: u64) -> Result<usize, i64> {
    let local_mac = virtio_net::mac_address()?;
    let deadline = interrupts::ticks() + timeout_ticks.min(300);
    loop {
        {
            let mut stack = NET_STATE.lock();
            drain_rx(&mut stack, local_mac)?;
            if let Some(dgram) = stack.pop_udp(local_port) {
                let n = dgram.payload.len().min(out.len());
                out[..n].copy_from_slice(&dgram.payload[..n]);
                return Ok(n);
            }
        }
        if interrupts::ticks() >= deadline {
            return Err(if timeout_ticks == 0 {
                EAGAIN
            } else {
                ETIMEDOUT
            });
        }
        core::hint::spin_loop();
    }
}

/// Syscall 68 (`SYS_NET_HTTP_GET`): establish a TCP connection, send HTTP/1.0 GET,
/// reassemble the response body until peer FIN, and return body length.
#[cfg(not(test))]
pub(crate) fn http_get(
    dst_ip_be: u32,
    dst_port: u16,
    path: &str,
    out: &mut [u8],
) -> Result<usize, i64> {
    if dst_port == 0 || path.is_empty() || !path.starts_with('/') || path.len() > 200 {
        return Err(EINVAL);
    }
    let dst_ip = dst_ip_be.to_be_bytes();
    let local_mac = virtio_net::mac_address()?;
    let mut stack = NET_STATE.lock();
    let dst_mac = resolve_next_hop(&mut stack, local_mac, dst_ip)?;

    let local_port = stack.next_ephemeral_port();
    let isn = 0x514e_0000u32.wrapping_add(u32::from(local_port));
    stack.tcp = Some(TcpConn {
        local_port,
        remote_ip: dst_ip,
        remote_port: dst_port,
        dst_mac,
        state: TcpState::SynSent,
        server_mode: false,
        peer_fin: false,
        parent_listen: None,
        accepted: true,
        snd_una: isn,
        snd_nxt: isn.wrapping_add(1),
        rcv_nxt: 0,
        rx_buf: Vec::new(),
    });

    // 1. TCP 3-way handshake: send SYN -> wait for SYN|ACK (handle_tcp replies ACK).
    let ip_id = stack.next_ip_id();
    let syn_frame = build_tcp_frame(
        local_mac,
        dst_mac,
        LOCAL_IP,
        dst_ip,
        ip_id,
        local_port,
        dst_port,
        isn,
        0,
        TCP_SYN,
        &[],
    );
    writeln!(
        Serial,
        "net: tcp tx flags=SYN seq={isn} ack=0 src=10.0.2.15:{local_port} dst={}.{}.{}.{}:{dst_port} state=SYN_SENT",
        dst_ip[0], dst_ip[1], dst_ip[2], dst_ip[3]
    )
    .ok();
    virtio_net::send_frame(&syn_frame)?;

    let hs_deadline = interrupts::ticks() + 250;
    loop {
        drain_rx(&mut stack, local_mac)?;
        match stack.tcp.as_ref().map(|c| c.state) {
            Some(TcpState::Established) => break,
            Some(TcpState::Reset) => {
                stack.tcp = None;
                return Err(EIO);
            }
            _ => {}
        }
        if interrupts::ticks() >= hs_deadline {
            stack.tcp = None;
            return Err(ETIMEDOUT);
        }
        core::hint::spin_loop();
    }

    // 2. Send HTTP/1.0 GET request over ESTABLISHED TCP stream.
    let mut req = Vec::with_capacity(64 + path.len());
    req.extend_from_slice(b"GET ");
    req.extend_from_slice(path.as_bytes());
    req.extend_from_slice(b" HTTP/1.0\r\nHost: 10.0.2.2\r\nConnection: close\r\n\r\n");

    let ip_id = stack.next_ip_id();
    let (req_seq, req_ack) = {
        let conn = stack.tcp.as_mut().expect("active tcp");
        let s = conn.snd_nxt;
        conn.snd_nxt = conn.snd_nxt.wrapping_add(req.len() as u32);
        (s, conn.rcv_nxt)
    };
    let req_frame = build_tcp_frame(
        local_mac,
        dst_mac,
        LOCAL_IP,
        dst_ip,
        ip_id,
        local_port,
        dst_port,
        req_seq,
        req_ack,
        TCP_PSH | TCP_ACK,
        &req,
    );
    writeln!(
        Serial,
        "net: http tx method=GET path={path} bytes={} seq={req_seq} ack={req_ack}",
        req.len()
    )
    .ok();
    virtio_net::send_frame(&req_frame)?;

    // 3. Receive response stream until server closes connection with FIN.
    let rx_deadline = interrupts::ticks() + 400;
    loop {
        drain_rx(&mut stack, local_mac)?;
        match stack.tcp.as_ref().map(|c| c.state) {
            Some(TcpState::Closed) => break,
            Some(TcpState::Reset) => {
                stack.tcp = None;
                return Err(EIO);
            }
            _ => {}
        }
        if interrupts::ticks() >= rx_deadline {
            stack.tcp = None;
            return Err(ETIMEDOUT);
        }
        core::hint::spin_loop();
    }

    let raw = stack.tcp.take().expect("closed tcp").rx_buf;
    let Some((status, body)) = parse_http_response(&raw) else {
        return Err(EIO);
    };
    writeln!(
        Serial,
        "net: http rx status={status} header_bytes={} body_bytes={}",
        raw.len() - body.len(),
        body.len()
    )
    .ok();
    if status != 200 {
        return Err(EIO);
    }
    let copy_len = body.len().min(out.len());
    out[..copy_len].copy_from_slice(&body[..copy_len]);
    Ok(copy_len)
}

#[cfg(not(test))]
fn http_request_complete(buf: &[u8]) -> bool {
    let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let headers = &buf[..hdr_end];
    let mut content_len = 0usize;
    if let Ok(hdr_str) = core::str::from_utf8(headers) {
        for line in hdr_str.split("\r\n").skip(1) {
            if let Some((k, v)) = line.split_once(':') {
                if k.trim().eq_ignore_ascii_case("content-length") {
                    content_len = v.trim().parse::<usize>().unwrap_or(0);
                }
            }
        }
    }
    buf.len() >= hdr_end + 4 + content_len
}

/// Syscall 69 (`SYS_NET_TCP_ACCEPT`): listen on `listen_port`, complete passive RFC 793
/// 3-way handshake (`LISTEN -> SYN_RCVD -> ESTABLISHED`), buffer the incoming HTTP request
/// until `\r\n\r\n`, and copy it into `out`. Keeps the connection open for `tcp_respond_and_close`.
#[cfg(not(test))]
pub(crate) fn tcp_accept_request(
    listen_port: u16,
    out: &mut [u8],
    timeout_ticks: u64,
) -> Result<usize, i64> {
    if listen_port == 0 || out.is_empty() {
        return Err(EINVAL);
    }
    let local_mac = virtio_net::mac_address()?;
    let mut stack = NET_STATE.lock();
    let isn = 0x714e_0000u32.wrapping_add(u32::from(stack.next_ephemeral_port()));
    stack.tcp = Some(TcpConn {
        local_port: listen_port,
        remote_ip: [0; 4],
        remote_port: 0,
        dst_mac: [0; 6],
        state: TcpState::Listen,
        server_mode: true,
        peer_fin: false,
        parent_listen: None,
        accepted: true,
        snd_una: isn,
        snd_nxt: isn,
        rcv_nxt: 0,
        rx_buf: Vec::new(),
    });
    writeln!(
        Serial,
        "net: tcp-srv listen port={listen_port} state=LISTEN"
    )
    .ok();

    let deadline = interrupts::ticks() + timeout_ticks.clamp(50, 1500);
    loop {
        drain_rx(&mut stack, local_mac)?;
        if let Some(conn) = stack.tcp.as_ref() {
            match conn.state {
                TcpState::Established => {
                    if http_request_complete(&conn.rx_buf)
                        || (conn.peer_fin && !conn.rx_buf.is_empty())
                    {
                        let copy_len = conn.rx_buf.len().min(out.len());
                        out[..copy_len].copy_from_slice(&conn.rx_buf[..copy_len]);
                        return Ok(copy_len);
                    }
                }
                TcpState::Reset => {
                    stack.tcp = None;
                    return Err(EIO);
                }
                _ => {}
            }
        }
        if interrupts::ticks() >= deadline {
            stack.tcp = None;
            return Err(ETIMEDOUT);
        }
        core::hint::spin_loop();
    }
}

/// Syscall 70 (`SYS_NET_TCP_RESPOND`): segment `resp` into <=1440 B TCP MSS frames,
/// wait for peer ACKs, perform active close (`FIN_WAIT_1 -> FIN_WAIT_2 -> CLOSED`),
/// and return total response bytes sent.
#[cfg(not(test))]
pub(crate) fn tcp_respond_and_close(resp: &[u8]) -> Result<usize, i64> {
    if resp.len() > MAX_HTTP_RESPONSE {
        return Err(EINVAL);
    }
    let local_mac = virtio_net::mac_address()?;
    let mut stack = NET_STATE.lock();
    let (local_port, remote_ip, remote_port, dst_mac) = match stack.tcp.as_ref() {
        Some(c) if c.server_mode && c.state == TcpState::Established => {
            (c.local_port, c.remote_ip, c.remote_port, c.dst_mac)
        }
        _ => return Err(EIO),
    };

    let mut cc = TcpCongestion::new(stack.tcp.as_ref().map(|c| c.snd_una).unwrap_or(0));
    let chunks: Vec<&[u8]> = resp.chunks(TCP_MSS).collect();
    let mut seq_starts = Vec::with_capacity(chunks.len());
    let base_seq = stack.tcp.as_ref().expect("active server tcp").snd_nxt;
    let mut cur_seq = base_seq;
    for chunk in &chunks {
        seq_starts.push(cur_seq);
        cur_seq = cur_seq.wrapping_add(chunk.len() as u32);
    }

    let mut acked_idx = 0usize;
    let mut next_idx = 0usize;
    let mut retries = 0u8;
    let mut sent_total = 0usize;

    while acked_idx < chunks.len() {
        // Transmit up to cc.window_segments() MSS segments back-to-back in flight!
        while next_idx < chunks.len() && (next_idx - acked_idx) < cc.window_segments() {
            let chunk = chunks[next_idx];
            let seg_seq = seq_starts[next_idx];
            let seg_ack = {
                let conn = stack.tcp.as_mut().expect("active server tcp");
                let end_seq = seg_seq.wrapping_add(chunk.len() as u32);
                if (end_seq.wrapping_sub(conn.snd_nxt) as i32) > 0 {
                    conn.snd_nxt = end_seq;
                    sent_total += chunk.len();
                }
                conn.rcv_nxt
            };
            let in_flight = next_idx - acked_idx + 1;
            let ip_id = stack.next_ip_id();
            let frame = build_tcp_frame(
                local_mac,
                dst_mac,
                LOCAL_IP,
                remote_ip,
                ip_id,
                local_port,
                remote_port,
                seg_seq,
                seg_ack,
                TCP_PSH | TCP_ACK,
                chunk,
            );
            writeln!(
                Serial,
                "net: tcp-srv tx flags=PSH|ACK seq={seg_seq} ack={seg_ack} len={} sent={sent_total}/{} in_flight={in_flight} cwnd={}",
                chunk.len(),
                resp.len(),
                cc.cwnd
            )
            .ok();
            virtio_net::send_frame(&frame)?;
            next_idx += 1;
        }

        // Wait for peer cumulative ACK advancing past seq_starts[acked_idx] + chunks[acked_idx].len()
        let prev_acked = acked_idx;
        let ack_deadline = interrupts::ticks() + 60;
        while interrupts::ticks() < ack_deadline {
            drain_rx(&mut stack, local_mac)?;
            match stack.tcp.as_ref() {
                Some(c) if c.state == TcpState::Reset => {
                    stack.tcp = None;
                    return Err(EIO);
                }
                Some(c) => {
                    let una = c.snd_una;
                    while acked_idx < next_idx {
                        let seg_end =
                            seq_starts[acked_idx].wrapping_add(chunks[acked_idx].len() as u32);
                        if (una.wrapping_sub(seg_end) as i32) >= 0 {
                            let _ = cc.on_ack(seg_end);
                            acked_idx += 1;
                        } else {
                            break;
                        }
                    }
                    if acked_idx > prev_acked {
                        retries = 0;
                        break;
                    }
                }
                None => return Err(EIO),
            }
            core::hint::spin_loop();
        }
        if acked_idx == prev_acked {
            retries += 1;
            if retries >= 3 {
                stack.tcp = None;
                return Err(ETIMEDOUT);
            }
            // Retransmit unacked window starting from acked_idx
            next_idx = acked_idx;
        }
    }

    // Active close: send FIN|ACK and transition ESTABLISHED -> FIN_WAIT_1 -> FIN_WAIT_2 -> CLOSED.
    let (fin_seq, fin_ack) = {
        let conn = stack.tcp.as_mut().expect("active server tcp");
        let s = conn.snd_nxt;
        conn.snd_nxt = conn.snd_nxt.wrapping_add(1);
        conn.state = TcpState::FinWait1;
        (s, conn.rcv_nxt)
    };
    let ip_id = stack.next_ip_id();
    let fin_frame = build_tcp_frame(
        local_mac,
        dst_mac,
        LOCAL_IP,
        remote_ip,
        ip_id,
        local_port,
        remote_port,
        fin_seq,
        fin_ack,
        TCP_FIN | TCP_ACK,
        &[],
    );
    writeln!(
        Serial,
        "net: tcp-srv tx flags=FIN|ACK seq={fin_seq} ack={fin_ack} state=FIN_WAIT_1"
    )
    .ok();
    virtio_net::send_frame(&fin_frame)?;

    let close_deadline = interrupts::ticks() + 80;
    while interrupts::ticks() < close_deadline {
        drain_rx(&mut stack, local_mac)?;
        if matches!(
            stack.tcp.as_ref().map(|c| c.state),
            Some(TcpState::Closed | TcpState::Reset)
        ) {
            break;
        }
        core::hint::spin_loop();
    }
    stack.tcp = None;
    Ok(resp.len())
}

/// R24 Multi-connection TCP socket API: create a listening socket slot in `tcp_pool`.
#[cfg(not(test))]
pub(crate) fn tcp_sock_listen(port: u16) -> Result<usize, i64> {
    if port == 0 {
        return Err(EINVAL);
    }
    let _mac = virtio_net::mac_address()?;
    let mut stack = NET_STATE.lock();
    let Some(id) = stack.tcp_pool.iter().position(Option::is_none) else {
        return Err(-23); // ENFILE
    };
    stack.tcp_pool[id] = Some(TcpConn {
        local_port: port,
        remote_ip: [0; 4],
        remote_port: 0,
        dst_mac: [0; 6],
        state: TcpState::Listen,
        server_mode: true,
        peer_fin: false,
        parent_listen: None,
        accepted: true,
        snd_una: 0,
        snd_nxt: 0,
        rcv_nxt: 0,
        rx_buf: Vec::new(),
    });
    writeln!(Serial, "net: sock listen id={id} port={port}").ok();
    Ok(id)
}

/// Non-blocking accept on a listening socket in `tcp_pool`. Returns an established child socket ID.
#[cfg(not(test))]
pub(crate) fn tcp_sock_accept(listen_id: usize) -> Result<Option<usize>, i64> {
    let local_mac = virtio_net::mac_address()?;
    let mut stack = NET_STATE.lock();
    drain_rx(&mut stack, local_mac)?;
    if !matches!(
        stack.tcp_pool.get(listen_id).and_then(|s| s.as_ref()),
        Some(c) if c.state == TcpState::Listen
    ) {
        return Err(EINVAL);
    }
    for (id, slot) in stack.tcp_pool.iter_mut().enumerate() {
        if let Some(conn) = slot.as_mut() {
            if conn.parent_listen == Some(listen_id)
                && !conn.accepted
                && conn.state == TcpState::Established
            {
                conn.accepted = true;
                writeln!(
                    Serial,
                    "net: sock accept listen={listen_id} child={id} remote={}.{}.{}.{}:{}",
                    conn.remote_ip[0],
                    conn.remote_ip[1],
                    conn.remote_ip[2],
                    conn.remote_ip[3],
                    conn.remote_port
                )
                .ok();
                return Ok(Some(id));
            }
        }
    }
    Ok(None)
}

/// Poll readiness bits (`POLLIN=1`, `POLLHUP=0x10`) for a socket slot in `tcp_pool`.
#[cfg(not(test))]
pub(crate) fn tcp_sock_poll_events(id: usize) -> u16 {
    let Ok(local_mac) = virtio_net::mac_address() else {
        return 0;
    };
    let mut stack = NET_STATE.lock();
    let _ = drain_rx(&mut stack, local_mac);
    let Some(conn) = stack.tcp_pool.get(id).and_then(|s| s.as_ref()) else {
        return 0x20; // POLLNVAL
    };
    match conn.state {
        TcpState::Listen => {
            let ready = stack.tcp_pool.iter().flatten().any(|c| {
                c.parent_listen == Some(id) && !c.accepted && c.state == TcpState::Established
            });
            u16::from(ready)
        }
        TcpState::Established => {
            if !conn.rx_buf.is_empty() || conn.peer_fin {
                1 // POLLIN
            } else {
                0
            }
        }
        TcpState::Closed | TcpState::Reset => 0x10 | u16::from(!conn.rx_buf.is_empty()),
        _ => 0,
    }
}

/// Non-blocking read from a connected socket in `tcp_pool`.
#[cfg(not(test))]
pub(crate) fn tcp_sock_read(id: usize, out: &mut [u8]) -> Result<usize, i64> {
    let local_mac = virtio_net::mac_address()?;
    let mut stack = NET_STATE.lock();
    drain_rx(&mut stack, local_mac)?;
    let Some(conn) = stack.tcp_pool.get_mut(id).and_then(|s| s.as_mut()) else {
        return Err(-9); // EBADF
    };
    if !conn.rx_buf.is_empty() {
        let take = conn.rx_buf.len().min(out.len());
        out[..take].copy_from_slice(&conn.rx_buf[..take]);
        conn.rx_buf.drain(..take);
        return Ok(take);
    }
    if conn.peer_fin || matches!(conn.state, TcpState::Closed | TcpState::Reset) {
        return Ok(0);
    }
    Err(EAGAIN)
}

/// Write response bytes over a connected socket in `tcp_pool` with MSS segmentation + ACK wait.
#[cfg(not(test))]
pub(crate) fn tcp_sock_write(id: usize, data: &[u8]) -> Result<usize, i64> {
    if data.len() > MAX_HTTP_RESPONSE {
        return Err(EINVAL);
    }
    let local_mac = virtio_net::mac_address()?;
    let mut stack = NET_STATE.lock();
    let (local_port, remote_ip, remote_port, dst_mac) =
        match stack.tcp_pool.get(id).and_then(|s| s.as_ref()) {
            Some(c) if c.state == TcpState::Established => {
                (c.local_port, c.remote_ip, c.remote_port, c.dst_mac)
            }
            _ => return Err(EIO),
        };
    for chunk in data.chunks(TCP_MSS) {
        let (seg_seq, seg_ack, expected_ack) = {
            let conn = stack.tcp_pool[id].as_mut().expect("active pool sock");
            let s = conn.snd_nxt;
            conn.snd_nxt = conn.snd_nxt.wrapping_add(chunk.len() as u32);
            (s, conn.rcv_nxt, conn.snd_nxt)
        };
        let mut acked = false;
        for _ in 0..3u8 {
            let ip_id = stack.next_ip_id();
            let frame = build_tcp_frame(
                local_mac,
                dst_mac,
                LOCAL_IP,
                remote_ip,
                ip_id,
                local_port,
                remote_port,
                seg_seq,
                seg_ack,
                TCP_PSH | TCP_ACK,
                chunk,
            );
            virtio_net::send_frame(&frame)?;
            let deadline = interrupts::ticks() + 60;
            while interrupts::ticks() < deadline {
                drain_rx(&mut stack, local_mac)?;
                match stack.tcp_pool[id].as_ref() {
                    Some(c) if c.state == TcpState::Reset => return Err(EIO),
                    Some(c) if (c.snd_una.wrapping_sub(expected_ack) as i32) >= 0 => {
                        acked = true;
                        break;
                    }
                    _ => {}
                }
                core::hint::spin_loop();
            }
            if acked {
                break;
            }
        }
        if !acked {
            return Err(ETIMEDOUT);
        }
    }
    Ok(data.len())
}

/// Close a socket slot in `tcp_pool` (active FIN|ACK close if Established, then free slot).
#[cfg(not(test))]
pub(crate) fn tcp_sock_close(id: usize) -> Result<(), i64> {
    let Ok(local_mac) = virtio_net::mac_address() else {
        return Ok(());
    };
    let mut stack = NET_STATE.lock();
    let Some(slot) = stack.tcp_pool.get_mut(id) else {
        return Ok(());
    };
    if let Some(conn) = slot.as_mut() {
        if conn.state == TcpState::Established {
            let (local_port, remote_ip, remote_port, dst_mac) = (
                conn.local_port,
                conn.remote_ip,
                conn.remote_port,
                conn.dst_mac,
            );
            let fin_seq = conn.snd_nxt;
            conn.snd_nxt = conn.snd_nxt.wrapping_add(1);
            let fin_ack = conn.rcv_nxt;
            conn.state = TcpState::FinWait1;
            let ip_id = stack.next_ip_id();
            let fin_frame = build_tcp_frame(
                local_mac,
                dst_mac,
                LOCAL_IP,
                remote_ip,
                ip_id,
                local_port,
                remote_port,
                fin_seq,
                fin_ack,
                TCP_FIN | TCP_ACK,
                &[],
            );
            let _ = virtio_net::send_frame(&fin_frame);
            let deadline = interrupts::ticks() + 40;
            while interrupts::ticks() < deadline {
                let _ = drain_rx(&mut stack, local_mac);
                if matches!(
                    stack.tcp_pool[id].as_ref().map(|c| c.state),
                    Some(TcpState::Closed | TcpState::Reset)
                ) {
                    break;
                }
                core::hint::spin_loop();
            }
        }
    }
    stack.tcp_pool[id] = None;
    writeln!(Serial, "net: sock close id={id}").ok();
    Ok(())
}

/// Build a minimal RFC 1035 DNS A-record query packet.
pub(crate) fn build_dns_query(txid: u16, name: &str) -> Result<Vec<u8>, i64> {
    if name.is_empty() || name.len() > 120 {
        return Err(EINVAL);
    }
    let mut pkt = Vec::with_capacity(32 + name.len());
    pkt.extend_from_slice(&txid.to_be_bytes());
    pkt.extend_from_slice(&0x0100u16.to_be_bytes()); // RD=1 standard query
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    pkt.extend_from_slice(&[0u8; 6]); // ANCOUNT/NSCOUNT/ARCOUNT = 0
    for label in name.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(EINVAL);
        }
        pkt.push(label.len() as u8);
        pkt.extend_from_slice(label.as_bytes());
    }
    pkt.push(0); // Root label
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QTYPE = A
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QCLASS = IN
    Ok(pkt)
}

/// Parse an RFC 1035 DNS response and extract the first IPv4 A record.
pub(crate) fn parse_dns_a_response(txid: u16, pkt: &[u8]) -> Option<[u8; 4]> {
    if pkt.len() < 12 {
        return None;
    }
    if u16::from_be_bytes([pkt[0], pkt[1]]) != txid {
        return None;
    }
    let flags = u16::from_be_bytes([pkt[2], pkt[3]]);
    if (flags & 0x8000) == 0 || (flags & 0x000f) != 0 {
        return None;
    }
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]);
    let ancount = u16::from_be_bytes([pkt[6], pkt[7]]);
    if ancount == 0 {
        return None;
    }
    let mut off = 12usize;
    for _ in 0..qdcount {
        off = skip_dns_name(pkt, off)?;
        off = off.checked_add(4)?;
        if off > pkt.len() {
            return None;
        }
    }
    for _ in 0..ancount {
        off = skip_dns_name(pkt, off)?;
        if off + 10 > pkt.len() {
            return None;
        }
        let rtype = u16::from_be_bytes([pkt[off], pkt[off + 1]]);
        let rclass = u16::from_be_bytes([pkt[off + 2], pkt[off + 3]]);
        let rdlen = usize::from(u16::from_be_bytes([pkt[off + 8], pkt[off + 9]]));
        off += 10;
        if off + rdlen > pkt.len() {
            return None;
        }
        if rtype == 1 && rclass == 1 && rdlen == 4 {
            return Some([pkt[off], pkt[off + 1], pkt[off + 2], pkt[off + 3]]);
        }
        off += rdlen;
    }
    None
}

fn skip_dns_name(pkt: &[u8], mut off: usize) -> Option<usize> {
    let mut steps = 0usize;
    while off < pkt.len() && steps < 64 {
        let b = pkt[off];
        if b == 0 {
            return Some(off + 1);
        }
        if (b & 0xc0) == 0xc0 {
            return (off + 2 <= pkt.len()).then_some(off + 2);
        }
        off = off.checked_add(1 + usize::from(b))?;
        steps += 1;
    }
    None
}

/// Syscall 87 (`SYS_NET_DNS`): resolve `name` via UDP RFC 1035 DNS A-record query.
#[cfg(not(test))]
pub(crate) fn dns_resolve(server_ip_be: u32, server_port: u16, name: &str) -> Result<u32, i64> {
    let txid = 0x514eu16;
    let query = build_dns_query(txid, name)?;
    let port = if server_port == 0 { 53 } else { server_port };
    let local_port = 53053u16;
    let _ = udp_send(server_ip_be, local_port, port, &query)?;
    let mut rx = [0u8; 512];
    let n = udp_recv(local_port, &mut rx, 250)?;
    let ip = parse_dns_a_response(txid, &rx[..n]).ok_or(EIO)?;
    writeln!(
        Serial,
        "net: dns resolved name={name} ip={}.{}.{}.{}",
        ip[0], ip[1], ip[2], ip[3]
    )
    .ok();
    Ok(u32::from_be_bytes(ip))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arp_and_icmp_echo_round_trip() {
        let local_mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        let gw_mac = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];
        let mut stack = NetStack::new();

        // Ingest an ARP reply from gateway 10.0.2.2
        let arp_reply = build_arp_frame(gw_mac, local_mac, 2, GATEWAY_IP, LOCAL_IP);
        assert!(stack.ingest_frame(local_mac, &arp_reply).is_none());
        assert_eq!(stack.cached_mac(GATEWAY_IP), Some(gw_mac));

        // Build an ICMP Echo Reply from gateway -> guest and verify checksum & seq capture
        let echo_reply = build_icmp_frame(
            gw_mac, local_mac, GATEWAY_IP, LOCAL_IP, 1, 0, 0x514e, 7, b"QIAN",
        );
        assert!(stack.ingest_frame(local_mac, &echo_reply).is_none());
        assert_eq!(stack.icmp_reply_seq, Some((7, GATEWAY_IP)));
    }

    #[test]
    fn udp_packet_build_and_demux() {
        let local_mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        let gw_mac = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];
        let mut stack = NetStack::new();

        let udp = build_udp_frame(
            gw_mac,
            local_mac,
            GATEWAY_IP,
            LOCAL_IP,
            2,
            9000,
            40000,
            b"QIAN-UDP-PONG-R18",
        );
        assert!(stack.ingest_frame(local_mac, &udp).is_none());
        let dgram = stack.pop_udp(40000).expect("queued UDP datagram");
        assert_eq!(dgram.src_ip, GATEWAY_IP);
        assert_eq!(dgram.src_port, 9000);
        assert_eq!(dgram.dst_port, 40000);
        assert_eq!(dgram.payload, b"QIAN-UDP-PONG-R18");
        assert!(stack.pop_udp(40000).is_none());
    }

    #[test]
    fn tcp_three_way_handshake_http_get_and_fin_teardown() {
        let local_mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        let gw_mac = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];
        let mut stack = NetStack::new();
        let local_port = stack.next_ephemeral_port();
        let isn = 0x514e_a410;
        let peer_isn = 0x1000_2000;

        stack.tcp = Some(TcpConn {
            local_port,
            remote_ip: GATEWAY_IP,
            remote_port: 8080,
            dst_mac: gw_mac,
            state: TcpState::SynSent,
            server_mode: false,
            peer_fin: false,
            parent_listen: None,
            accepted: true,
            snd_una: isn,
            snd_nxt: isn + 1,
            rcv_nxt: 0,
            rx_buf: Vec::new(),
        });

        // 1. Server sends SYN|ACK -> client enters ESTABLISHED and returns ACK
        let syn_ack = build_tcp_frame(
            gw_mac,
            local_mac,
            GATEWAY_IP,
            LOCAL_IP,
            10,
            8080,
            local_port,
            peer_isn,
            isn + 1,
            TCP_SYN | TCP_ACK,
            &[],
        );
        let ack = stack
            .ingest_frame(local_mac, &syn_ack)
            .expect("client ACK after SYN|ACK");
        assert_eq!(stack.tcp.as_ref().unwrap().state, TcpState::Established);
        assert_eq!(ack[ETH_HEADER_LEN + IPV4_HEADER_LEN + 13], TCP_ACK);

        // 2. Server sends HTTP/1.0 response in two segments + FIN
        let seg1_data = b"HTTP/1.0 200 OK\r\nContent-Length: 14\r\n\r\nHELLO-";
        let seg2_data = b"QIAN-TCP";
        let seg1 = build_tcp_frame(
            gw_mac,
            local_mac,
            GATEWAY_IP,
            LOCAL_IP,
            11,
            8080,
            local_port,
            peer_isn + 1,
            isn + 1,
            TCP_PSH | TCP_ACK,
            seg1_data,
        );
        assert!(stack.ingest_frame(local_mac, &seg1).is_some());

        let seg2 = build_tcp_frame(
            gw_mac,
            local_mac,
            GATEWAY_IP,
            LOCAL_IP,
            12,
            8080,
            local_port,
            peer_isn + 1 + seg1_data.len() as u32,
            isn + 1,
            TCP_PSH | TCP_ACK | TCP_FIN,
            seg2_data,
        );
        let fin_ack = stack
            .ingest_frame(local_mac, &seg2)
            .expect("client FIN|ACK on server FIN");
        assert_eq!(stack.tcp.as_ref().unwrap().state, TcpState::Closed);
        assert_eq!(
            fin_ack[ETH_HEADER_LEN + IPV4_HEADER_LEN + 13],
            TCP_FIN | TCP_ACK
        );

        let (status, body) = parse_http_response(&stack.tcp.as_ref().unwrap().rx_buf).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, b"HELLO-QIAN-TCP");
    }

    #[test]
    fn tcp_server_passive_open_and_active_close() {
        let local_mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        let gw_mac = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];
        let mut stack = NetStack::new();
        let server_isn = 0x714e_1000;
        let client_isn = 0x2000_0000;

        stack.tcp = Some(TcpConn {
            local_port: 8080,
            remote_ip: [0; 4],
            remote_port: 0,
            dst_mac: [0; 6],
            state: TcpState::Listen,
            server_mode: true,
            peer_fin: false,
            parent_listen: None,
            accepted: true,
            snd_una: server_isn,
            snd_nxt: server_isn,
            rcv_nxt: 0,
            rx_buf: Vec::new(),
        });

        // 1. Client SYN -> Server replies SYN|ACK and enters SYN_RCVD
        let syn = build_tcp_frame(
            gw_mac,
            local_mac,
            GATEWAY_IP,
            LOCAL_IP,
            1,
            51234,
            8080,
            client_isn,
            0,
            TCP_SYN,
            &[],
        );
        let syn_ack = stack.ingest_frame(local_mac, &syn).expect("server SYN|ACK");
        assert_eq!(stack.tcp.as_ref().unwrap().state, TcpState::SynRcvd);
        assert_eq!(
            syn_ack[ETH_HEADER_LEN + IPV4_HEADER_LEN + 13],
            TCP_SYN | TCP_ACK
        );

        // 2. Client ACK + HTTP GET request -> Server enters ESTABLISHED and ACKs payload
        let req = b"GET /index.html HTTP/1.0\r\nHost: qianos\r\n\r\n";
        let ack_req = build_tcp_frame(
            gw_mac,
            local_mac,
            GATEWAY_IP,
            LOCAL_IP,
            2,
            51234,
            8080,
            client_isn + 1,
            server_isn + 1,
            TCP_PSH | TCP_ACK,
            req,
        );
        let ack = stack
            .ingest_frame(local_mac, &ack_req)
            .expect("server ACK for request");
        assert_eq!(stack.tcp.as_ref().unwrap().state, TcpState::Established);
        assert_eq!(ack[ETH_HEADER_LEN + IPV4_HEADER_LEN + 13], TCP_ACK);
        assert_eq!(stack.tcp.as_ref().unwrap().rx_buf, req);

        // 3. Server sends FIN -> FIN_WAIT_1 -> client ACKs -> FIN_WAIT_2 -> client FIN -> CLOSED
        let conn = stack.tcp.as_mut().unwrap();
        conn.snd_nxt += 1;
        conn.state = TcpState::FinWait1;
        let peer_ack = build_tcp_frame(
            gw_mac,
            local_mac,
            GATEWAY_IP,
            LOCAL_IP,
            3,
            51234,
            8080,
            client_isn + 1 + req.len() as u32,
            server_isn + 2,
            TCP_ACK,
            &[],
        );
        assert!(stack.ingest_frame(local_mac, &peer_ack).is_none());
        assert_eq!(stack.tcp.as_ref().unwrap().state, TcpState::FinWait2);

        let peer_fin = build_tcp_frame(
            gw_mac,
            local_mac,
            GATEWAY_IP,
            LOCAL_IP,
            4,
            51234,
            8080,
            client_isn + 1 + req.len() as u32,
            server_isn + 2,
            TCP_FIN | TCP_ACK,
            &[],
        );
        let final_ack = stack
            .ingest_frame(local_mac, &peer_fin)
            .expect("server final ACK");
        assert_eq!(stack.tcp.as_ref().unwrap().state, TcpState::Closed);
        assert_eq!(final_ack[ETH_HEADER_LEN + IPV4_HEADER_LEN + 13], TCP_ACK);
    }

    #[test]
    fn tcp_multi_connection_pool_interleaved_clients() {
        let local_mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        let gw_mac = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];
        let mut stack = NetStack::new();
        stack.tcp_pool[0] = Some(TcpConn {
            local_port: 8080,
            remote_ip: [0; 4],
            remote_port: 0,
            dst_mac: [0; 6],
            state: TcpState::Listen,
            server_mode: true,
            peer_fin: false,
            parent_listen: None,
            accepted: true,
            snd_una: 0,
            snd_nxt: 0,
            rcv_nxt: 0,
            rx_buf: Vec::new(),
        });

        // Two simultaneous clients send SYN before either finishes handshake!
        let syn1 = build_tcp_frame(
            gw_mac,
            local_mac,
            GATEWAY_IP,
            LOCAL_IP,
            1,
            50001,
            8080,
            100,
            0,
            TCP_SYN,
            &[],
        );
        let syn2 = build_tcp_frame(
            gw_mac,
            local_mac,
            GATEWAY_IP,
            LOCAL_IP,
            2,
            50002,
            8080,
            200,
            0,
            TCP_SYN,
            &[],
        );
        assert!(stack.ingest_frame(local_mac, &syn1).is_some());
        assert!(stack.ingest_frame(local_mac, &syn2).is_some());
        assert_eq!(stack.tcp_pool[1].as_ref().unwrap().state, TcpState::SynRcvd);
        assert_eq!(stack.tcp_pool[2].as_ref().unwrap().state, TcpState::SynRcvd);

        // Interleaved ACKs + HTTP requests
        let isn1 = stack.tcp_pool[1].as_ref().unwrap().snd_nxt;
        let isn2 = stack.tcp_pool[2].as_ref().unwrap().snd_nxt;
        let req2 = build_tcp_frame(
            gw_mac,
            local_mac,
            GATEWAY_IP,
            LOCAL_IP,
            3,
            50002,
            8080,
            201,
            isn2,
            TCP_PSH | TCP_ACK,
            b"GET /c2\r\n\r\n",
        );
        let req1 = build_tcp_frame(
            gw_mac,
            local_mac,
            GATEWAY_IP,
            LOCAL_IP,
            4,
            50001,
            8080,
            101,
            isn1,
            TCP_PSH | TCP_ACK,
            b"GET /c1\r\n\r\n",
        );
        assert!(stack.ingest_frame(local_mac, &req2).is_some());
        assert!(stack.ingest_frame(local_mac, &req1).is_some());
        assert_eq!(
            stack.tcp_pool[1].as_ref().unwrap().rx_buf,
            b"GET /c1\r\n\r\n"
        );
        assert_eq!(
            stack.tcp_pool[2].as_ref().unwrap().rx_buf,
            b"GET /c2\r\n\r\n"
        );
        assert_eq!(stack.tcp_pool[1].as_ref().unwrap().parent_listen, Some(0));
        assert!(!stack.tcp_pool[1].as_ref().unwrap().accepted);
    }

    #[test]
    fn tcp_aimd_slow_start_congestion_avoidance_and_fast_retransmit() {
        let mut cc = TcpCongestion::new(1000);
        assert_eq!(cc.cwnd, TCP_MSS * 2);
        assert_eq!(cc.window_segments(), 2);

        for i in 1..=6u32 {
            assert!(!cc.on_ack(1000 + i * TCP_MSS as u32));
        }
        assert_eq!(cc.cwnd, TCP_MSS * 8);
        assert_eq!(cc.window_segments(), 8);

        let before = cc.cwnd;
        assert!(!cc.on_ack(1000 + 7 * TCP_MSS as u32));
        assert!(cc.cwnd > before && cc.cwnd < before + TCP_MSS);

        let dup = 1000 + 7 * TCP_MSS as u32;
        assert!(!cc.on_ack(dup));
        assert!(!cc.on_ack(dup));
        assert!(cc.on_ack(dup));
        assert_eq!(cc.retransmits, 1);
        assert_eq!(cc.cwnd, cc.ssthresh);
        assert!(cc.cwnd <= TCP_MSS * 5);
    }

    #[test]
    fn dns_rfc1035_query_and_a_record_response() {
        let q = build_dns_query(0x1234, "qianos.lab").unwrap();
        assert_eq!(&q[0..2], &0x1234u16.to_be_bytes());
        assert!(q.windows(7).any(|w| w == b"\x06qianos"));

        // Craft matching RFC 1035 A-record reply -> 10.0.2.99
        let mut resp = q.clone();
        resp[2] = 0x81; // QR=1, RD=1
        resp[3] = 0x80; // RA=1, RCODE=0
        resp[6..8].copy_from_slice(&1u16.to_be_bytes()); // ANCOUNT=1
                                                         // Answer: compressed pointer 0xc00c -> name, TYPE=A(1), CLASS=IN(1), TTL=60, RDLEN=4, 10.0.2.99
        resp.extend_from_slice(&[
            0xc0, 0x0c, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x3c, 0x00, 0x04, 10, 0, 2, 99,
        ]);
        assert_eq!(parse_dns_a_response(0x1234, &resp), Some([10, 0, 2, 99]));
        assert_eq!(parse_dns_a_response(0x9999, &resp), None);
    }
}
