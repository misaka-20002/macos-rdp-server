//! Sans-I/O reliable RDPEUDP **v1** transport state machine.
//!
//! Feed it inbound datagrams + a monotonic millisecond clock; it returns the
//! application bytes to deliver (in order, exactly once) and the datagrams to
//! put on the wire. No sockets, no async — the caller owns I/O and the clock,
//! which makes the whole thing deterministically testable (two instances driven
//! against each other over an in-memory lossy channel; see the tests).
//!
//! # Scope (M2b-2)
//!
//! - Passive (server) **and** active (client) open, so two instances can talk.
//! - Reliable, in-order, de-duplicated delivery: the receiver buffers
//!   out-of-order datagrams and delivers contiguous runs, and reports what it has
//!   and misses in the ACK vector. The sender releases exactly the packets the
//!   peer's vector reports, and resends one when three sent later have arrived, or
//!   on RTO. `snSourceAck` alone releases nothing: it is the highest number seen.
//! - The send window is bounded by the peer's `uReceiveWindowSize` and a NewReno
//!   congestion window that also reacts to the peer's CN flag. No FEC.
//!
//! The on-wire framing is v1 ([`crate::datagram`]); the algorithm here is
//! framing-agnostic and is what an RDPEUDP2 codec would later reuse.

use std::collections::{BTreeMap, VecDeque};

use crate::datagram::{Datagram, SourcePacket};
use crate::pdu::{
    AckVectorElement, AckVectorHeader, FecFlags, FecHeader, SourcePayloadHeader, UdpVersion,
    VectorElementState,
};

/// Which end of the connection this instance is. macrdp (the RDP server) is the
/// passive [`Role::Server`]; [`Role::Client`] exists so two instances can be
/// driven against each other in tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Active opener — sends the SYN.
    Client,
    /// Passive opener — waits for a SYN, replies SYN+ACK.
    Server,
}

/// Delivery policy for the source-packet data path (MS-RDPEUDP §1.3.2).
///
/// The SYN/SYN+ACK handshake is identical in both modes; only how source
/// payloads are received and sent differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeliveryMode {
    /// `UdpFecR` — reliable, in-order, de-duplicated: out-of-order datagrams are
    /// buffered and delivered as contiguous runs; our own data is retransmitted
    /// on RTO until cumulatively acked. The Phase-1 default.
    #[default]
    Reliable,
    /// `UdpFecL` — lossy: source payloads are **delivered on arrival** (no
    /// in-order head-of-line blocking — *the whole point*), and our own data is
    /// sent **once, never retransmitted**. The upper layer tolerates loss (DTLS
    /// records are independent and self-deduplicating; audio drops a stale frame
    /// for free), and loss *recovery* — where wanted — comes from FEC (P2.3), not
    /// retransmission. A reliable ordered stream head-of-line-blocks on its own
    /// loss exactly like TCP, which is why video-under-loss needs this mode.
    Lossy,
}

/// Per-connection configuration.
#[derive(Debug, Clone, Copy)]
pub struct Config {
    /// Advertised receive window, in datagrams (`uReceiveWindowSize`).
    pub recv_window: u16,
    /// Our MTU (1132..=1232 per spec); bounds the per-packet payload.
    pub mtu: u16,
    /// Our initial sequence number (the first source-packet sequence we send).
    pub initial_seq: u32,
    /// Retransmit timeout, milliseconds.
    pub rto_ms: u64,
    /// Reliable (`UdpFecR`) vs lossy (`UdpFecL`) delivery policy. Defaults to
    /// [`DeliveryMode::Reliable`] so existing callers are unchanged.
    pub mode: DeliveryMode,
    /// Lossy-only redundancy spike (P2.3 FEC pivot): emit each new source
    /// datagram **twice** (same sequence number, same bytes) so that on an
    /// independent-loss link of rate `p` a payload is lost only at `p²`. The
    /// peer's RDPEUDP receiver de-duplicates by sequence number (the same
    /// mechanism that drops a normal retransmit), so the upper layer never sees
    /// the copy — no double-play. A poor-man's 1+1 repetition code standing in
    /// for the structurally-unavailable Reed-Solomon FEC (modern Windows
    /// negotiates RDPUDP2, which has no FEC — see
    /// `docs/rdp-udp-multitransport-feasibility.md` "P2.3 FEC capture RESULT").
    /// Ignored unless `mode == Lossy`. Default `false` (every existing caller is
    /// byte-identical).
    pub duplicate_lossy_sends: bool,
    /// Keepalive: once established, if nothing has been sent for this many ms,
    /// send a pure ACK of the last received datagram. MS-RDPEUDP §3.1.1.9: "If
    /// there is no data to send, each endpoint MUST periodically acknowledge the
    /// last received datagram", and a peer that hears nothing for 65 s closes the
    /// connection (MS-RDPEUDP2 §3.1.1.3 bounds the interval at 16 s). Without it a
    /// tunnel carrying no data goes silent from our side and mstsc drops it 65 s
    /// in. `0` disables.
    pub keepalive_ms: u64,
}

/// Default [`Config::keepalive_ms`]: inside MS-RDPEUDP2's 16 s bound, and well
/// inside MS-RDPEUDP's 65 s.
pub const DEFAULT_KEEPALIVE_MS: u64 = 10_000;

impl Default for Config {
    fn default() -> Self {
        Self {
            recv_window: 64,
            mtu: 1232,
            initial_seq: 0,
            rto_ms: 300,
            mode: DeliveryMode::Reliable,
            duplicate_lossy_sends: false,
            keepalive_ms: DEFAULT_KEEPALIVE_MS,
        }
    }
}

/// What a [`RdpeudpState::step`]/[`RdpeudpState::enqueue`] call produced.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct StepOutput {
    /// Application payloads to hand up, in order, each exactly once.
    pub delivered: Vec<Vec<u8>>,
    /// Encoded datagrams to transmit.
    pub to_send: Vec<Vec<u8>>,
    /// Diagnostics: how many **data** segments were retransmitted this step, because
    /// the peer reported later ones without them or their RTO elapsed. The state machine is sans-I/O and silent;
    /// the caller (the UDP listener) logs this so a lossy-link soak can confirm
    /// the recovery path is actually firing. Zero on a clean link.
    pub retransmits: usize,
    /// Diagnostics: the client SYN was retransmitted this step (RTO during the
    /// handshake). Server instances never set this (they don't send a SYN).
    pub syn_retransmit: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnState {
    /// Server, before any SYN.
    Listen,
    /// Client, SYN sent, awaiting SYN+ACK.
    SynSent,
    /// Server, SYN+ACK sent, awaiting a datagram that acknowledges our ISN.
    ///
    /// A SYN alone proves only that someone can send from the source address,
    /// which is trivially spoofed. Until the peer acknowledges the ISN we sent in
    /// the SYN+ACK (which it can only know if it received it), the server
    /// delivers nothing upward and sends nothing but SYN+ACKs answering SYNs,
    /// so a spoofed source can't make it do work or send traffic for it.
    SynReceived,
    Established,
}

struct Unacked {
    seq: u32,
    /// `snCoded` of the latest transmission. Every transmission takes a new one,
    /// so it orders them in time, which `seq` can't for a retransmission.
    coded: u32,
    payload: Vec<u8>,
    last_sent_ms: u64,
    /// Retransmissions so far; each doubles the RTO.
    retries: u32,
    /// The peer has it, but not yet everything before it.
    acked: bool,
    /// Taken to be lost: due for retransmission, and no longer in flight.
    lost: bool,
}

/// The largest RTO backoff shift: the wait grows to `rto_ms << MAX_RTO_BACKOFF_SHIFT`
/// (16x, 4.8 s at the default 300 ms) and stays there.
const MAX_RTO_BACKOFF_SHIFT: u32 = 4;

/// A datagram is lost once one sent this many transmissions later has arrived
/// (MS-RDPEUDP 3.1.1.4.1).
const LOSS_THRESHOLD: u32 = 3;

/// Send an ACK of ACKs with every this many data packets (MS-RDPEUDP 2.2.2.6).
const ACK_OF_ACKS_INTERVAL: u32 = 20;

/// Congestion window limits, in datagrams.
///
/// `MIN_CWND` is above a textbook minimum, and a loss takes 30%, not half: a video
/// stream that loses 1-2% on Wi-Fi would otherwise fall seconds behind (see
/// `video_over_a_lossy_link_keeps_flowing`). The encoder lowers its bitrate itself.
const INITIAL_CWND: usize = 10;
const MIN_CWND: usize = 16;
/// The window after an RTO, when ACKs have stopped altogether.
const RTO_CWND: usize = 4;

/// `a` is after `b` in 32-bit wrapping sequence space.
fn seq_after(a: u32, b: u32) -> bool {
    a != b && seq_leq(b, a)
}

/// NewReno (MS-RDPEUDP 3.1.1.8 asks for some variant of it), in datagrams.
struct Congestion {
    cwnd: usize,
    ssthresh: usize,
    /// Datagrams acknowledged towards the next increase in congestion avoidance.
    credit: usize,
    /// First sequence number not yet sent at the last reduction. Losses below it
    /// belong to the same event and don't reduce the window again.
    recovery_end: u32,
}

impl Congestion {
    fn new(first_seq: u32) -> Self {
        Self {
            cwnd: INITIAL_CWND,
            ssthresh: usize::MAX,
            credit: 0,
            recovery_end: first_seq,
        }
    }

    fn on_ack(&mut self, acked: usize) {
        if self.cwnd < self.ssthresh {
            self.cwnd = (self.cwnd + acked).min(self.ssthresh);
            return;
        }
        self.credit += acked;
        if self.credit >= self.cwnd {
            self.credit -= self.cwnd;
            self.cwnd += 1;
        }
    }

    /// React to the loss of `seq`; `false` if that event was already handled.
    fn on_loss(&mut self, seq: u32, send_next: u32) -> bool {
        if !seq_leq(self.recovery_end, seq) {
            return false;
        }
        self.ssthresh = (self.cwnd * 7 / 10).max(MIN_CWND);
        self.cwnd = self.ssthresh;
        self.credit = 0;
        self.recovery_end = send_next;
        true
    }
}

/// A reliable RDPEUDP v1 transport endpoint.
pub struct RdpeudpState {
    role: Role,
    state: ConnState,
    cfg: Config,

    // Negotiated from the peer's SYN / SYN+ACK.
    peer_recv_window: u16,
    /// The peer's initial sequence number (from its SYNDATA). The server echoes
    /// it as `snSourceAck` in the SYN+ACK (matching real Windows).
    peer_isn: u32,
    /// The RDP-UDP version negotiated from the client's SYNEX (defaults to
    /// [`UdpVersion::V2`] if the client sent no SYNEX). A `V3` result means the
    /// data path upgrades to RDPEUDP2 framing after the handshake.
    negotiated_version: UdpVersion,

    // Send side.
    send_next: u32,
    /// `snCoded` of the next data packet, retransmissions included.
    coded_next: u32,
    out_queue: VecDeque<u8>,
    /// Sent and not cumulatively acknowledged, with no gaps in `seq`.
    unacked: VecDeque<Unacked>,
    congestion: Congestion,
    /// Highest `snCoded` the peer is known to have received.
    newest_acked_coded: Option<u32>,
    /// The next data packet must carry CWR.
    cwr_pending: bool,
    since_ack_of_acks: u32,
    /// Smoothed round-trip time, once measured.
    srtt_ms: Option<u64>,
    syn_last_sent_ms: u64,
    /// When we last emitted any datagram; drives the keepalive.
    last_sent_ms: u64,

    // Receive side.
    recv_next: u32,
    reorder: BTreeMap<u32, Vec<u8>>,
    need_ack: bool,
    have_peer_seq: bool,

    // For `stall_report` only.
    last_ack: Option<(FecHeader, AckVectorHeader)>,
    undecodable: u32,
    last_undecodable: Vec<u8>,
}

/// `a <= b` in 32-bit wrapping sequence space (RFC 793 style).
fn seq_leq(a: u32, b: u32) -> bool {
    b.wrapping_sub(a) < 0x8000_0000
}

/// Whether a cumulative ack covers our SYN (`isn`) without acknowledging
/// anything we haven't sent: `isn <= ack < send_next`.
fn acks_our_isn(ack: u32, isn: u32, send_next: u32) -> bool {
    seq_leq(isn, ack) && ack != send_next && seq_leq(ack, send_next)
}

impl RdpeudpState {
    pub fn new(role: Role, cfg: Config) -> Self {
        Self {
            role,
            state: match role {
                Role::Client => ConnState::SynSent, // becomes active on `start`
                Role::Server => ConnState::Listen,
            },
            cfg,
            peer_recv_window: 1,
            peer_isn: 0,
            negotiated_version: UdpVersion::V2,
            // The SYN consumes one sequence number (it carries `initial_seq` as its
            // own seq), so the first *source* packet is `initial_seq + 1`. This
            // matches real Windows: a server SYN+ACK acks `client_ISN` for the SYN
            // alone, and the client's first data is `client_ISN + 1`. (Verified
            // against mstsc — without the +1 the receiver is off by one and buffers
            // every data packet forever; see `recv_next` init on the SYN below.)
            send_next: cfg.initial_seq.wrapping_add(1),
            coded_next: cfg.initial_seq.wrapping_add(1),
            out_queue: VecDeque::new(),
            unacked: VecDeque::new(),
            congestion: Congestion::new(cfg.initial_seq.wrapping_add(1)),
            newest_acked_coded: None,
            cwr_pending: false,
            since_ack_of_acks: 0,
            srtt_ms: None,
            syn_last_sent_ms: 0,
            last_sent_ms: 0,
            recv_next: 0,
            reorder: BTreeMap::new(),
            need_ack: false,
            have_peer_seq: false,
            last_ack: None,
            undecodable: 0,
            last_undecodable: Vec::new(),
        }
    }

    /// What the sender is waiting for, if the oldest packet has been without an
    /// acknowledgement for `after_ms` or longer. Headers only, no payload of ours.
    pub fn stall_report(&self, now_ms: u64, after_ms: u64, first_sent_ms: &mut Option<(u32, u64)>) -> Option<String> {
        let oldest = self.unacked.front()?;
        match *first_sent_ms {
            Some((seq, since)) if seq == oldest.seq => {
                if now_ms.saturating_sub(since) < after_ms {
                    return None;
                }
            }
            _ => {
                *first_sent_ms = Some((oldest.seq, now_ms));
                return None;
            }
        }
        Some(format!(
            "oldest={} retries={} lost={} unacked={} acked_after_it={} in_flight={} cwnd={} peer_window={} queued={} \
             next={} coded_next={} srtt_ms={:?} last_ack={:?} undecodable={} last_undecodable={:02x?}",
            oldest.seq,
            oldest.retries,
            oldest.lost,
            self.unacked.len(),
            self.unacked.iter().filter(|e| e.acked).count(),
            self.in_flight(),
            self.congestion.cwnd,
            self.peer_recv_window,
            self.out_queue.len(),
            self.send_next,
            self.coded_next,
            self.srtt_ms,
            self.last_ack,
            self.undecodable,
            self.last_undecodable,
        ))
    }

    /// How many packets the peer has not acknowledged, sent or not.
    pub fn waiting(&self) -> usize {
        self.out_queue.len() + self.unacked.iter().filter(|e| !e.acked).count()
    }

    pub fn is_established(&self) -> bool {
        self.state == ConnState::Established
    }

    /// The RDP-UDP version negotiated from the client's SYNEX: at most
    /// [`UdpVersion::V2`], as there is no data path with RDPEUDP2 framing.
    pub fn negotiated_version(&self) -> UdpVersion {
        self.negotiated_version
    }

    /// The next in-order source sequence number the receiver expects. Exposed for
    /// diagnostics (the listener logs it against an incoming data packet's seq to
    /// pin the post-handshake sequence convention against real clients).
    pub fn recv_next(&self) -> u32 {
        self.recv_next
    }

    /// Client: emit the initial SYN. Server: no-op (it waits for the SYN).
    pub fn start(&mut self, now_ms: u64) -> StepOutput {
        let mut out = StepOutput::default();
        if self.role == Role::Client {
            self.state = ConnState::SynSent;
            self.syn_last_sent_ms = now_ms;
            out.to_send.push(self.encode_syn());
        }
        self.pump(now_ms, &mut out);
        out
    }

    /// Queue application bytes for reliable delivery, then pump.
    pub fn enqueue(&mut self, now_ms: u64, data: &[u8]) -> StepOutput {
        self.out_queue.extend(data.iter().copied());
        let mut out = StepOutput::default();
        self.pump(now_ms, &mut out);
        out
    }

    /// Process an inbound datagram (or `None` for a timer-only tick), then pump.
    pub fn step(&mut self, now_ms: u64, inbound: Option<&[u8]>) -> StepOutput {
        let mut out = StepOutput::default();
        if let Some(bytes) = inbound {
            if let Ok(dg) = Datagram::decode(bytes) {
                self.handle(now_ms, &dg, &mut out);
            } else {
                self.undecodable = self.undecodable.saturating_add(1);
                self.last_undecodable = bytes[..bytes.len().min(32)].to_vec();
            }
            // Malformed datagrams are dropped (UDP — anything can arrive).
        }
        self.pump(now_ms, &mut out);
        out
    }

    fn handle(&mut self, now_ms: u64, dg: &Datagram, out: &mut StepOutput) {
        // Learn the peer's first sequence number from its SYN / SYN+ACK.
        if let Some(syn) = &dg.syn {
            self.peer_recv_window = self.peer_recv_window.max(dg.fec.recv_window).max(1);
            self.peer_isn = syn.initial_seq;
            // The highest version that both sides know (MS-RDPEUDP 3.1.5.1.3). Data is
            // framed as in V1 and V2 here: with V3 in the answer, the client would send
            // RDPEUDP2 packets. A SYN with no SYNEX leaves the V2 default.
            if let Some(ex) = &dg.syn_ex {
                self.negotiated_version = match ex.udp_version {
                    UdpVersion::V1 => UdpVersion::V1,
                    UdpVersion::V2 | UdpVersion::V3 => UdpVersion::V2,
                };
            }
            if !self.have_peer_seq {
                // The peer's SYN occupies `initial_seq`; its first source packet is
                // `initial_seq + 1` (the SYN consumes a sequence number, like TCP).
                self.recv_next = syn.initial_seq.wrapping_add(1);
                self.have_peer_seq = true;
            }
            match self.role {
                // Server: a (possibly duplicate) SYN — (re)send SYN+ACK. The open
                // completes only when the peer acknowledges our ISN (`SynReceived`).
                Role::Server => {
                    if self.state != ConnState::Established {
                        self.state = ConnState::SynReceived;
                    }
                    out.to_send.push(self.encode_syn_ack());
                }
                // Client: the SYN+ACK completes our open. Acknowledge it at once,
                // as the three-way handshake requires: the server waits for that
                // acknowledgement before it treats the connection as open.
                Role::Client => {
                    if self.state == ConnState::SynSent {
                        self.state = ConnState::Established;
                        self.need_ack = true;
                    }
                }
            }
        } else {
            self.peer_recv_window = dg.fec.recv_window.max(1);
            if self.state == ConnState::SynReceived {
                // Return routability: only a peer that received our SYN+ACK knows
                // the ISN it carried. Anything else is dropped unprocessed.
                if !acks_our_isn(
                    dg.fec.snd_source_ack as u32,
                    self.cfg.initial_seq,
                    self.send_next,
                ) {
                    return;
                }
                self.state = ConnState::Established;
            }
        }

        if let Some(vector) = &dg.ack_vector {
            self.last_ack = Some((dg.fec, vector.clone()));
            self.process_ack(now_ms, &dg.fec, vector);
        }

        // Take in a source payload.
        if let Some(src) = &dg.source {
            self.recv_source(src, out);
        }
    }

    /// MS-RDPEUDP 2.2.2.1 / 2.2.2.7: `snSourceAck` is the **highest** sequence
    /// number the peer has seen, not a cumulative ACK. The ACK vector walks down
    /// from it and says which packets arrived; the others still have to be resent.
    fn process_ack(&mut self, now_ms: u64, fec: &FecHeader, vector: &AckVectorHeader) {
        let highest = fec.snd_source_ack as u32;
        if !seq_after(self.send_next, highest) {
            return; // acknowledges something never sent
        }
        let in_flight = self.in_flight();
        let was_limited = in_flight >= self.congestion.cwnd;

        let mut newly_acked = 0;
        if let Some(first) = self.unacked.front().map(|e| e.seq) {
            let mut seq = highest;
            'vector: for element in &vector.elements {
                // Windows encodes a run of n as n - 1.
                for _ in 0..=element.run_length {
                    if !seq_leq(first, seq) {
                        break 'vector;
                    }
                    let entry = &mut self.unacked[seq.wrapping_sub(first) as usize];
                    if element.state == VectorElementState::Received && !entry.acked {
                        entry.acked = true;
                        entry.payload = Vec::new();
                        newly_acked += 1;
                        // The ACK of a retransmitted packet may be for an earlier
                        // copy, so it says nothing about time or order.
                        if entry.retries == 0 {
                            if self
                                .newest_acked_coded
                                .is_none_or(|newest| seq_after(entry.coded, newest))
                            {
                                self.newest_acked_coded = Some(entry.coded);
                            }
                            if !fec.flags.contains(FecFlags::ACK_DELAYED) {
                                let sample = now_ms.saturating_sub(entry.last_sent_ms);
                                self.srtt_ms =
                                    Some(self.srtt_ms.map_or(sample, |s| (7 * s + sample) / 8));
                            }
                        }
                    }
                    seq = seq.wrapping_sub(1);
                }
            }
        }
        while self.unacked.front().is_some_and(|e| e.acked) {
            self.unacked.pop_front();
        }
        if newly_acked > 0 && was_limited {
            self.congestion.on_ack(newly_acked);
        }

        if let Some(newest) = self.newest_acked_coded {
            for entry in self.unacked.iter_mut().filter(|e| !e.acked && !e.lost) {
                if seq_leq(entry.coded.wrapping_add(LOSS_THRESHOLD), newest) {
                    entry.lost = true;
                    self.cwr_pending |= self.congestion.on_loss(entry.seq, self.send_next);
                }
            }
        }
        if fec.flags.contains(FecFlags::CN) {
            self.cwr_pending |= self.congestion.on_loss(highest, self.send_next);
        }
    }

    /// Datagrams believed to be on the wire.
    fn in_flight(&self) -> usize {
        self.unacked.iter().filter(|e| !e.acked && !e.lost).count()
    }

    /// The RTO before backoff: twice the RTT, but at least `rto_ms`
    /// (MS-RDPEUDP 3.1.6.1).
    fn base_rto_ms(&self) -> u64 {
        self.cfg.rto_ms.max(2 * self.srtt_ms.unwrap_or(0))
    }

    fn recv_source(&mut self, src: &SourcePacket, out: &mut StepOutput) {
        let seq = src.header.sn_source_start;
        if !self.have_peer_seq {
            // Data before we learned the peer's ISN: adopt it.
            self.recv_next = seq;
            self.have_peer_seq = true;
        }
        self.need_ack = true;

        if self.cfg.mode == DeliveryMode::Lossy {
            // Lossy: deliver on arrival, never buffer for ordering, never block on
            // a gap (the whole point). We don't dedup here — the upper layer (DTLS)
            // drops any duplicate/replayed record itself, and on a clean in-order
            // link there are no duplicates. `recv_next` still advances
            // monotonically to the highest seen seq + 1 so our cumulative ACK
            // reports forward progress; under loss it over-reports, but a lossy
            // sender never retransmits on that ACK, so it's harmless.
            out.delivered.push(src.payload.clone());
            if seq_leq(self.recv_next, seq) {
                self.recv_next = seq.wrapping_add(1);
            }
            return;
        }

        if seq == self.recv_next {
            out.delivered.push(src.payload.clone());
            self.recv_next = self.recv_next.wrapping_add(1);
            // Drain any contiguous buffered datagrams.
            while let Some(payload) = self.reorder.remove(&self.recv_next) {
                out.delivered.push(payload);
                self.recv_next = self.recv_next.wrapping_add(1);
            }
        } else if seq_leq(self.recv_next, seq)
            && seq.wrapping_sub(self.recv_next) < u32::from(self.cfg.recv_window.max(1))
        {
            // Future datagram inside the receive window we advertise: buffer it
            // (dedup by seq). A peer may not send past that window, so anything
            // further ahead is dropped rather than held: buffering every future
            // sequence number would let a peer grow memory without bound.
            self.reorder
                .entry(seq)
                .or_insert_with(|| src.payload.clone());
        }
        // else: already-delivered duplicate — ignore (but still re-ACK).
    }

    /// Retransmit timed-out packets, send new data within the window, and emit a
    /// trailing pure ACK if one is still owed.
    fn pump(&mut self, now_ms: u64, out: &mut StepOutput) {
        // Client SYN retransmission.
        if self.state == ConnState::SynSent
            && now_ms.wrapping_sub(self.syn_last_sent_ms) >= self.cfg.rto_ms
        {
            self.syn_last_sent_ms = now_ms;
            out.to_send.push(self.encode_syn());
            out.syn_retransmit = true;
        }

        if !self.is_established() {
            return;
        }

        // One selective-ACK vector for every datagram emitted this pump (the
        // receive state doesn't change while we only send), piggybacked on data
        // and used for the trailing pure ACK.
        let ack_vector = self.ack_vector();
        let mut sent_data = false;

        // An RTO that elapsed is a loss too, and a sign that ACKs have stopped, so
        // the window falls to `RTO_CWND`. Each retransmission of the same packet
        // doubles its wait (up to `MAX_RTO_BACKOFF_SHIFT`), so a peer that stops
        // acknowledging gets less and less traffic, not a steady stream.
        let base_rto = self.base_rto_ms();
        for entry in self.unacked.iter_mut().filter(|e| !e.acked && !e.lost) {
            let rto = base_rto << entry.retries.min(MAX_RTO_BACKOFF_SHIFT);
            if now_ms.wrapping_sub(entry.last_sent_ms) >= rto {
                entry.lost = true;
                self.congestion.on_loss(entry.seq, self.send_next);
                self.congestion.cwnd = RTO_CWND;
                self.cwr_pending = true;
            }
        }

        // Resend what was lost, oldest first: the peer can't deliver past a gap.
        let mut in_flight = self.in_flight();
        for i in 0..self.unacked.len() {
            if in_flight >= self.congestion.cwnd {
                break;
            }
            if !self.unacked[i].lost || self.unacked[i].acked {
                continue;
            }
            let coded = self.coded_next;
            let entry = &mut self.unacked[i];
            entry.lost = false;
            entry.coded = coded;
            entry.last_sent_ms = now_ms;
            entry.retries = entry.retries.saturating_add(1);
            let (seq, payload) = (entry.seq, entry.payload.clone());
            let datagram = self.encode_data(seq, payload, &ack_vector);
            out.to_send.push(datagram);
            sent_data = true;
            in_flight += 1;
            out.retransmits += 1;
        }

        // Send new data while the peer's receive window and the congestion window
        // allow. (Lossy flows keep nothing in `unacked`, so neither blocks them.)
        let max_payload = (self.cfg.mtu as usize)
            .saturating_sub(HEADERS_OVERHEAD)
            .max(1);
        while !self.out_queue.is_empty()
            && self.unacked.len() < self.peer_recv_window as usize
            && in_flight < self.congestion.cwnd
        {
            let take = self.out_queue.len().min(max_payload);
            let payload: Vec<u8> = self.out_queue.drain(..take).collect();
            let seq = self.send_next;
            self.send_next = self.send_next.wrapping_add(1);
            // Reliable: keep it until acknowledged. Lossy: send once and forget.
            if self.cfg.mode == DeliveryMode::Reliable {
                self.unacked.push_back(Unacked {
                    seq,
                    coded: self.coded_next,
                    payload: payload.clone(),
                    last_sent_ms: now_ms,
                    retries: 0,
                    acked: false,
                    lost: false,
                });
                in_flight += 1;
            }
            let datagram = self.encode_data(seq, payload, &ack_vector);
            // Lossy redundancy spike: ship a second identical copy (same seq) so
            // independent loss only costs us at p². The peer de-dups by seq, so
            // the upper layer never sees it. Reliable mode never duplicates (it
            // retransmits instead).
            if self.cfg.mode == DeliveryMode::Lossy && self.cfg.duplicate_lossy_sends {
                out.to_send.push(datagram.clone());
            }
            out.to_send.push(datagram);
            sent_data = true;
        }

        // Any owed ACK was piggybacked on data; otherwise send a pure ACK.
        if self.need_ack && !sent_data {
            out.to_send.push(
                Datagram::ack(self.ack_num(), self.cfg.recv_window, ack_vector)
                    .encode()
                    .expect("encode ack"),
            );
        }
        if sent_data || self.need_ack {
            self.need_ack = false;
        }

        // Keepalive: nothing at all sent for `keepalive_ms` (this pump included).
        if out.to_send.is_empty()
            && self.cfg.keepalive_ms > 0
            && now_ms.wrapping_sub(self.last_sent_ms) >= self.cfg.keepalive_ms
        {
            out.to_send.push(
                Datagram::ack(self.ack_num(), self.cfg.recv_window, self.ack_vector())
                    .encode()
                    .expect("encode keepalive ack"),
            );
        }
        if !out.to_send.is_empty() {
            self.last_sent_ms = now_ms;
        }
    }

    /// `snSourceAck`: the highest sequence number seen. Before any data that is the
    /// peer's ISN (or -1 before its SYN).
    fn ack_num(&self) -> i32 {
        if !self.have_peer_seq {
            return -1;
        }
        self.highest_seen() as i32
    }

    fn highest_seen(&self) -> u32 {
        // The reorder buffer holds only what is ahead of `recv_next`, but its keys
        // are plain integers: compare by distance so a wrap doesn't matter.
        let ahead = self
            .reorder
            .keys()
            .map(|seq| seq.wrapping_sub(self.recv_next))
            .max();
        match ahead {
            Some(ahead) => self.recv_next.wrapping_add(ahead),
            None => self.recv_next.wrapping_sub(1),
        }
    }

    /// The ACK vector: runs of received / missing datagrams from `snSourceAck` down
    /// (MS-RDPEUDP 2.2.2.7), covering our receive window. Windows writes a run of n
    /// as n - 1. mstsc ignores an ACK whose vector is empty, so with no data yet
    /// it acknowledges the SYN, as Windows does.
    fn ack_vector(&self) -> AckVectorHeader {
        let mut elements: Vec<AckVectorElement> = Vec::new();
        if !self.have_peer_seq {
            return AckVectorHeader { elements };
        }
        let mut seq = self.highest_seen();
        let lowest = {
            let in_order = self.recv_next.wrapping_sub(self.peer_isn).saturating_sub(1);
            self.recv_next
                .wrapping_sub(in_order.min(u32::from(self.cfg.recv_window)).max(1))
        };
        while seq_leq(lowest, seq) {
            let state = if seq_after(self.recv_next, seq) || self.reorder.contains_key(&seq) {
                VectorElementState::Received
            } else {
                VectorElementState::NotYetReceived
            };
            match elements.last_mut() {
                Some(run) if run.state == state && run.run_length < 63 => run.run_length += 1,
                _ => elements.push(AckVectorElement {
                    state,
                    run_length: 0,
                }),
            }
            seq = seq.wrapping_sub(1);
        }
        AckVectorHeader { elements }
    }

    /// One data packet with the current ACK, taking the next `snCoded`.
    fn encode_data(&mut self, seq: u32, payload: Vec<u8>, ack_vector: &AckVectorHeader) -> Vec<u8> {
        let coded = self.coded_next;
        self.coded_next = coded.wrapping_add(1);
        let mut datagram = Datagram::data(
            self.ack_num(),
            self.cfg.recv_window,
            ack_vector.clone(),
            SourcePacket {
                header: SourcePayloadHeader {
                    sn_coded: coded,
                    sn_source_start: seq,
                },
                payload,
            },
        );
        if self.cfg.mode == DeliveryMode::Reliable {
            if std::mem::take(&mut self.cwr_pending) {
                datagram.fec.flags |= FecFlags::CWR;
            }
            self.since_ack_of_acks += 1;
            if self.since_ack_of_acks >= ACK_OF_ACKS_INTERVAL {
                self.since_ack_of_acks = 0;
                let cumulative = self.unacked.front().map_or(self.send_next, |e| e.seq);
                datagram = datagram.with_ack_of_acks(cumulative.wrapping_sub(1));
            }
        }
        datagram.encode().expect("encode data")
    }

    fn encode_syn(&self) -> Vec<u8> {
        let syn = crate::pdu::SynData {
            initial_seq: self.cfg.initial_seq,
            upstream_mtu: self.cfg.mtu,
            downstream_mtu: self.cfg.mtu,
        };
        Datagram::syn(self.ack_num(), self.cfg.recv_window, syn, None, None)
            .encode()
            .expect("encode syn")
    }

    /// Server reply: a SYN+ACK echoing the client's ISN as `snSourceAck` and the
    /// negotiated version in its SYNEX — byte-shaped like a real Windows server's
    /// (no ack vector, no cookie hash). See [`Datagram::syn_ack`].
    fn encode_syn_ack(&self) -> Vec<u8> {
        let syn = crate::pdu::SynData {
            initial_seq: self.cfg.initial_seq,
            upstream_mtu: self.cfg.mtu,
            downstream_mtu: self.cfg.mtu,
        };
        Datagram::syn_ack(
            self.peer_isn,
            self.cfg.recv_window,
            syn,
            self.negotiated_version,
        )
        .encode()
        .expect("encode syn+ack")
    }
}

/// FEC header (8) + ACK vector (4, min) + ACK of ACKs (4) + source payload header (8).
const HEADERS_OVERHEAD: usize = 8 + 4 + 4 + 8;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stall_is_reported_with_what_is_waited_for() {
        let cfg = Config { initial_seq: 100, ..Config::default() };
        let mut server = RdpeudpState::new(Role::Server, cfg);
        let mut client = RdpeudpState::new(Role::Client, Config::default());
        let syn = client.start(0).to_send.remove(0);
        let syn_ack = server.step(0, Some(&syn)).to_send.remove(0);
        let ack = client.step(0, Some(&syn_ack)).to_send.remove(0);
        server.step(0, Some(&ack));
        let mut since = None;
        assert_eq!(server.stall_report(0, 1000, &mut since), None);
        server.enqueue(0, b"never arrives");
        assert_eq!(server.stall_report(0, 1000, &mut since), None);
        server.step(500, Some(&[1, 2, 3]));
        assert_eq!(server.stall_report(500, 1000, &mut since), None);
        let report = server.stall_report(1000, 1000, &mut since).unwrap();
        assert!(report.starts_with("oldest=101 ") && report.contains("undecodable=1 "), "{report}");
        assert!(!report.contains("never"));
    }

    fn cfg(initial_seq: u32) -> Config {
        Config {
            recv_window: 8,
            mtu: 1132, // → small-ish payloads exercise fragmentation
            initial_seq,
            rto_ms: 100,
            mode: DeliveryMode::Reliable,
            duplicate_lossy_sends: false,
            keepalive_ms: 0,
        }
    }

    /// A DATA datagram whose cumulative ack is `ack`, carrying `payload` at `seq`.
    fn data_with_ack(ack: u32, seq: u32, payload: &[u8]) -> Vec<u8> {
        Datagram::data(
            ack as i32,
            8,
            AckVectorHeader {
                elements: Vec::new(),
            },
            SourcePacket {
                header: SourcePayloadHeader {
                    sn_coded: seq,
                    sn_source_start: seq,
                },
                payload: payload.to_vec(),
            },
        )
        .encode()
        .expect("encode data")
    }

    /// A server that has answered a SYN from a client with ISN 1000, and the ISN
    /// it put in its SYN+ACK.
    fn server_after_syn(server_isn: u32) -> RdpeudpState {
        let mut client = RdpeudpState::new(Role::Client, cfg(1000));
        let mut server = RdpeudpState::new(Role::Server, cfg(server_isn));
        for syn in client.start(0).to_send {
            let out = server.step(0, Some(&syn));
            assert_eq!(out.to_send.len(), 1, "a SYN is answered with one SYN+ACK");
        }
        server
    }

    /// Return routability: a spoofed source never sees the SYN+ACK, so it can't
    /// acknowledge the server's ISN. Until something does, the server delivers
    /// nothing and sends nothing, whatever arrives.
    #[test]
    fn server_waits_for_an_ack_of_its_isn() {
        let isn = 0x5eed_0001;
        let mut server = server_after_syn(isn);
        assert!(!server.is_established());

        // A blind sender's guesses: no ack, a wrong ack, and an ack of data the
        // server never sent. None opens the connection or gets anything back.
        for ack in [
            u32::MAX,
            isn.wrapping_sub(1),
            isn.wrapping_add(1),
            isn.wrapping_add(100),
        ] {
            let out = server.step(1, Some(&data_with_ack(ack, 1001, b"\x16\x03\x01hello")));
            assert!(
                !server.is_established(),
                "ack {ack:#x} must not open the connection"
            );
            assert!(
                out.delivered.is_empty(),
                "nothing may be delivered before the open"
            );
            assert!(
                out.to_send.is_empty(),
                "nothing may be sent for an unproven peer"
            );
        }
        // Nor do timer ticks make it send anything (no keepalive, no retransmit).
        for now in [1_000, 20_000, 60_000] {
            assert!(server.step(now, None).to_send.is_empty());
        }

        // The real client's ack of the ISN opens it, and its data is delivered.
        let out = server.step(
            60_001,
            Some(&data_with_ack(isn, 1001, b"\x16\x03\x01hello")),
        );
        assert!(server.is_established());
        assert_eq!(out.delivered, vec![b"\x16\x03\x01hello".to_vec()]);
    }

    /// A duplicate SYN (a client retransmit) is answered again but doesn't open
    /// the connection either.
    #[test]
    fn a_repeated_syn_does_not_open_the_connection() {
        let mut client = RdpeudpState::new(Role::Client, cfg(1000));
        let mut server = RdpeudpState::new(Role::Server, cfg(9000));
        let syn = client.start(0).to_send.remove(0);
        for now in 0..3 {
            assert_eq!(server.step(now, Some(&syn)).to_send.len(), 1);
            assert!(!server.is_established());
        }
    }

    /// The client acknowledges the SYN+ACK at once, without waiting for data of
    /// its own, so a server that speaks first isn't left waiting.
    #[test]
    fn the_client_acks_the_syn_ack_at_once() {
        let mut client = RdpeudpState::new(Role::Client, cfg(1000));
        let mut server = RdpeudpState::new(Role::Server, cfg(9000));
        let syn = client.start(0).to_send.remove(0);
        let syn_ack = server.step(0, Some(&syn)).to_send.remove(0);
        let acks = client.step(0, Some(&syn_ack)).to_send;
        assert_eq!(acks.len(), 1, "one pure ACK of the SYN+ACK");
        server.step(0, Some(&acks[0]));
        assert!(server.is_established());
    }

    /// The reorder buffer holds only what fits the receive window we advertise:
    /// a peer can't make it grow by sending far-future sequence numbers.
    #[test]
    fn reorder_buffer_is_bounded_by_the_receive_window() {
        let (_client, mut server, now) = handshook();
        let next = server.recv_next;
        let window = u32::from(cfg(0).recv_window);
        // Inside the window (but not next): buffered.
        server.step(
            now,
            Some(&data_with_ack(9000, next.wrapping_add(window - 1), b"in")),
        );
        assert_eq!(server.reorder.len(), 1);
        // At or beyond the window edge, or far ahead: dropped.
        for ahead in [window, window + 1, 1_000, 0x7fff_ffff] {
            server.step(
                now,
                Some(&data_with_ack(9000, next.wrapping_add(ahead), b"out")),
            );
        }
        assert_eq!(
            server.reorder.len(),
            1,
            "far-future datagrams must not be buffered"
        );
    }

    /// A packet that keeps going unacknowledged is retransmitted with a doubling
    /// wait (capped), not at a fixed rate.
    #[test]
    fn retransmits_back_off() {
        let (_client, mut server, now) = handshook();
        server.enqueue(now, b"payload");
        let rto = cfg(0).rto_ms;
        let mut times = Vec::new();
        for t in now..now + 40 * rto {
            if server.step(t, None).retransmits > 0 {
                times.push(t - now);
            }
        }
        // 1x, then 2x, 4x, 8x, 16x, 16x ... the RTO after each retransmission.
        let gaps: Vec<u64> = times.windows(2).map(|w| w[1] - w[0]).collect();
        assert_eq!(times.first(), Some(&rto));
        assert_eq!(&gaps[..4], &[2 * rto, 4 * rto, 8 * rto, 16 * rto]);
        assert!(
            gaps[4..].iter().all(|g| *g == 16 * rto),
            "capped at 16x: {gaps:?}"
        );
    }

    /// Drive client↔server to the established state.
    fn handshook() -> (RdpeudpState, RdpeudpState, u64) {
        let mut client = RdpeudpState::new(Role::Client, cfg(1000));
        let mut server = RdpeudpState::new(Role::Server, cfg(9000));
        let mut now = 0;
        let o = client.start(now);
        // SYN → server
        for dg in o.to_send {
            let so = server.step(now, Some(&dg));
            for back in so.to_send {
                // The client's ACK of the SYN+ACK completes the server's open.
                for ack in client.step(now, Some(&back)).to_send {
                    server.step(now, Some(&ack));
                }
            }
        }
        now += 1;
        assert!(client.is_established() && server.is_established());
        (client, server, now)
    }

    #[test]
    fn handshake_establishes_both_ends() {
        let (c, s, _) = handshook();
        assert!(c.is_established());
        assert!(s.is_established());
    }

    /// A server whose handshake finished at `now` (the SYN+ACK was its last
    /// send), with the given keepalive.
    fn handshook_with_keepalive(keepalive_ms: u64) -> (RdpeudpState, RdpeudpState, u64) {
        let mut client = RdpeudpState::new(Role::Client, cfg(1000));
        let mut server = RdpeudpState::new(
            Role::Server,
            Config {
                keepalive_ms,
                ..cfg(9000)
            },
        );
        let now = 0;
        for dg in client.start(now).to_send {
            for back in server.step(now, Some(&dg)).to_send {
                // The client's ACK of the SYN+ACK completes the server's open.
                for ack in client.step(now, Some(&back)).to_send {
                    server.step(now, Some(&ack));
                }
            }
        }
        assert!(client.is_established() && server.is_established());
        (client, server, now)
    }

    /// Idle ticks from `from` to `to` ms (inclusive) every `step` ms; returns
    /// `(tick time, datagram)` for everything sent.
    fn idle(sm: &mut RdpeudpState, from: u64, to: u64, step: u64) -> Vec<(u64, Vec<u8>)> {
        let mut sent = Vec::new();
        let mut t = from;
        while t <= to {
            for dg in sm.step(t, None).to_send {
                sent.push((t, dg));
            }
            t += step;
        }
        sent
    }

    /// MS-RDPEUDP §3.1.1.9: with nothing to send, an endpoint must still
    /// acknowledge the last received datagram periodically, or the peer drops
    /// the connection after 65 s. An idle established server sends one pure
    /// ACK every `keepalive_ms`, and nothing in between.
    #[test]
    fn an_idle_server_sends_keepalive_acks() {
        let (_client, mut server, now) = handshook_with_keepalive(10_000);
        let sent = idle(&mut server, now + 100, now + 35_000, 100);
        let times: Vec<u64> = sent.iter().map(|(t, _)| *t).collect();
        assert_eq!(times, [10_000, 20_000, 30_000]);
        for (_, dg) in &sent {
            let d = Datagram::decode(dg).expect("keepalive decodes");
            assert!(
                d.fec.flags.contains(crate::pdu::FecFlags::ACK),
                "a keepalive is an ACK"
            );
            assert!(d.source.is_none() && d.syn.is_none(), "and carries no data");
        }
    }

    /// Any send resets the keepalive clock, so a flow carrying data never gets
    /// extra keepalives.
    #[test]
    fn a_send_postpones_the_keepalive() {
        let (mut client, mut server, now) = handshook_with_keepalive(10_000);
        assert!(idle(&mut server, now + 100, now + 8_000, 100).is_empty());
        // Data at 8 s, acknowledged by the client, so nothing is retransmitted.
        let data = server.enqueue(now + 8_000, b"data").to_send;
        assert!(!data.is_empty());
        for dg in data {
            for ack in client.step(now + 8_000, Some(&dg)).to_send {
                server.step(now + 8_000, Some(&ack));
            }
        }
        let sent = idle(&mut server, now + 8_100, now + 18_500, 100);
        let times: Vec<u64> = sent.iter().map(|(t, _)| *t).collect();
        assert_eq!(
            times,
            [18_000],
            "first keepalive 10 s after the data, not at 10 s"
        );
    }

    #[test]
    fn keepalive_zero_disables_it() {
        let (_client, mut server, now) = handshook_with_keepalive(0);
        assert!(idle(&mut server, now + 100, now + 70_000, 100).is_empty());
    }

    /// The peer takes a keepalive as a plain ACK: nothing delivered, it stays
    /// established, and it doesn't answer (a pure ACK is not acknowledged).
    #[test]
    fn the_peer_accepts_a_keepalive_quietly() {
        let (mut client, mut server, now) = handshook_with_keepalive(10_000);
        let sent = idle(&mut server, now + 100, now + 10_000, 100);
        assert_eq!(sent.len(), 1);
        let out = client.step(now + 10_000, Some(&sent[0].1));
        assert!(out.delivered.is_empty() && out.to_send.is_empty());
        assert!(client.is_established());
    }

    #[test]
    fn delivers_in_order_no_loss() {
        let (mut client, mut server, mut now) = handshook();
        let msg = b"the quick brown fox jumps over the lazy dog".repeat(5);
        let out = client.enqueue(now, &msg);
        let mut delivered = Vec::new();
        let mut wire = out.to_send;
        // Bounce datagrams until quiescent.
        for _ in 0..200 {
            if wire.is_empty() {
                break;
            }
            let mut next_wire = Vec::new();
            for dg in wire.drain(..) {
                let so = server.step(now, Some(&dg));
                for p in so.delivered {
                    delivered.extend_from_slice(&p);
                }
                for back in so.to_send {
                    let co = client.step(now, Some(&back));
                    next_wire.extend(co.to_send);
                }
            }
            now += 1;
            wire = next_wire;
        }
        assert_eq!(delivered, msg);
    }

    /// End-to-end capture validation: feed a **real Microsoft client's SYN**
    /// (V3/EUDP2, with cookie hash) into a server `RdpeudpState` configured with
    /// the **real server's** ISN/window/MTU, and assert the SYN+ACK it emits is
    /// the **real server's SYN+ACK** captured in reply, but for the version: V2 is the
    /// highest one that the data path has.
    #[test]
    fn server_syn_ack_matches_capture_end_to_end() {
        #[rustfmt::skip]
        let client_syn: [u8; 84] = [
            0xff, 0xff, 0xff, 0xff, 0x00, 0x40, 0x18, 0x01, 0x64, 0x7a, 0x02, 0xbc, 0x04, 0xd0,
            0x04, 0xd0, 0x43, 0x33, 0x3c, 0x63, 0xee, 0x77, 0x40, 0x6e, 0x97, 0xdf, 0x80, 0x0c,
            0xa1, 0xfd, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01, 0x01, 0xcb, 0x86, 0x4c, 0x5b,
            0x54, 0x3a, 0xdc, 0x7a, 0x7a, 0x36, 0x7b, 0xb8, 0x11, 0x20, 0x71, 0x7c, 0x28, 0x6d,
            0x09, 0x3d, 0x3f, 0x3a, 0xd8, 0x80, 0x2c, 0x59, 0x4f, 0x4f, 0x21, 0x99, 0x86, 0x94,
        ];
        #[rustfmt::skip]
        let expected_syn_ack: [u8; 20] = [
            0x64, 0x7a, 0x02, 0xbc, 0x00, 0x40, 0x10, 0x05, 0x61, 0xf7, 0xb6, 0xe3, 0x04, 0xd0,
            0x04, 0xd0, 0x00, 0x01, 0x00, 0x02,
        ];

        // The real server used ISN 0x61f7b6e3, window 64, MTU 1232.
        let mut server = RdpeudpState::new(
            Role::Server,
            Config {
                recv_window: 64,
                mtu: 1232,
                initial_seq: 0x61f7_b6e3,
                rto_ms: 300,
                mode: DeliveryMode::Reliable,
                duplicate_lossy_sends: false,
                keepalive_ms: 0,
            },
        );
        let out = server.step(0, Some(&client_syn));

        // The SYN alone doesn't open the connection: the server waits for the
        // client to acknowledge the ISN its SYN+ACK carries.
        assert!(!server.is_established());
        assert_eq!(
            server.negotiated_version(),
            UdpVersion::V2,
            "the client offers V3, which has no data path here"
        );
        assert_eq!(out.to_send.len(), 1, "exactly one SYN+ACK, no extra acks");
        assert_eq!(
            out.to_send[0], expected_syn_ack,
            "but for the version, the answer is the captured one of a Windows server"
        );
    }

    /// Deterministic lossy/reordering/duplicating channel: a tiny LCG decides,
    /// per datagram, to drop / duplicate / hold-and-reorder. Asserts the full
    /// message is still delivered in order.
    #[test]
    fn delivers_under_loss_reorder_dup() {
        for seed in [1u64, 7, 42, 1234] {
            let (mut client, mut server, mut now) = handshook();
            let msg: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
            client.enqueue(now, &msg);

            // Each "wire" holds (deliver_at_ms, bytes). A held packet models reorder.
            let mut c2s: Vec<(u64, Vec<u8>)> = Vec::new();
            let mut s2c: Vec<(u64, Vec<u8>)> = Vec::new();
            let mut rng = seed;
            let next = |rng: &mut u64| {
                *rng = rng
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (*rng >> 33) as u32
            };
            // Seed the wires with the client's initial output.
            for o in client.step(now, None).to_send {
                c2s.push((now, o));
            }

            let mut delivered = Vec::new();
            for _round in 0..20000 {
                let done = delivered.len() >= msg.len() && c2s.is_empty() && s2c.is_empty();
                if done {
                    break;
                }

                // Deliver due client→server datagrams (with loss/dup).
                let (due, held): (Vec<_>, Vec<_>) = c2s.into_iter().partition(|(t, _)| *t <= now);
                c2s = held;
                for (_, dg) in due {
                    let r = next(&mut rng) % 10;
                    if r == 0 {
                        continue; // drop
                    }
                    let times = if r == 1 { 2 } else { 1 }; // occasional dup
                    for _ in 0..times {
                        let so = server.step(now, Some(&dg));
                        for p in so.delivered {
                            delivered.extend_from_slice(&p);
                        }
                        for back in so.to_send {
                            // reorder: random small delay
                            let delay = u64::from(next(&mut rng) % 3);
                            s2c.push((now + delay, back));
                        }
                    }
                }

                // Deliver due server→client datagrams.
                let (due, held): (Vec<_>, Vec<_>) = s2c.into_iter().partition(|(t, _)| *t <= now);
                s2c = held;
                for (_, dg) in due {
                    if next(&mut rng) % 10 == 0 {
                        continue; // drop
                    }
                    let co = client.step(now, Some(&dg));
                    for back in co.to_send {
                        let delay = u64::from(next(&mut rng) % 3);
                        c2s.push((now + delay, back));
                    }
                }

                // Advance the clock; periodically fire timers so retransmits flow.
                now += 1;
                if now % 50 == 0 {
                    for o in client.step(now, None).to_send {
                        c2s.push((now, o));
                    }
                    let so = server.step(now, None);
                    for o in so.to_send {
                        s2c.push((now, o));
                    }
                }
            }
            assert_eq!(delivered, msg, "seed {seed}: full in-order delivery");
        }
    }

    /// The diagnostic `StepOutput.retransmits` counter increments when an
    /// unacked data segment's RTO elapses (the signal a lossy-link soak watches),
    /// and stays zero while the segment is still fresh / once it's acked.
    #[test]
    fn retransmit_counter_reports_rto_resends() {
        let (_client, mut server, now) = handshook();
        let rto = server.cfg.rto_ms;

        // Server sends one data segment; it's now in-flight (unacked).
        let out = server.enqueue(now, b"hello over udp");
        assert!(!out.to_send.is_empty(), "data segment went on the wire");
        assert_eq!(out.retransmits, 0, "first send is not a retransmit");

        // Before the RTO elapses, a timer tick must NOT retransmit.
        let out = server.step(now + rto - 1, None);
        assert_eq!(out.retransmits, 0, "still within RTO — no resend");

        // Once the RTO elapses with no ACK, the segment is retransmitted.
        let out = server.step(now + rto, None);
        assert_eq!(out.retransmits, 1, "RTO elapsed → exactly one resend");
        assert!(
            !out.to_send.is_empty(),
            "the retransmitted datagram is emitted"
        );

        // After the peer cumulatively ACKs it, the window drains and further
        // ticks neither resend nor count.
        let ack = Datagram::ack(
            server.send_next.wrapping_sub(1) as i32,
            8,
            server.ack_vector(),
        )
        .encode()
        .expect("encode ack");
        server.step(now + rto, Some(&ack));
        let out = server.step(now + rto * 4, None);
        assert_eq!(
            out.retransmits, 0,
            "acked segment is no longer retransmitted"
        );
    }

    // ---- Acknowledgement, loss and congestion --------------------------------

    /// A Windows-style ACK: `runs` go down from `highest` as (received, count).
    fn windows_ack(highest: u32, flags: FecFlags, runs: &[(bool, u8)]) -> Vec<u8> {
        let elements = runs
            .iter()
            .map(|(received, count)| AckVectorElement {
                state: if *received {
                    VectorElementState::Received
                } else {
                    VectorElementState::NotYetReceived
                },
                run_length: count - 1,
            })
            .collect();
        let mut ack = Datagram::ack(highest as i32, 1024, AckVectorHeader { elements });
        ack.fec.flags |= flags;
        ack.encode().unwrap()
    }

    /// A server with `n` packets (9001..) in flight.
    fn server_with_in_flight(n: usize) -> (RdpeudpState, u64) {
        let (_client, mut server, now) = handshook();
        server.peer_recv_window = 1024;
        server.congestion.cwnd = 64;
        let size = usize::from(server.cfg.mtu) - HEADERS_OVERHEAD;
        assert_eq!(server.enqueue(now, &vec![7; n * size]).to_send.len(), n);
        (server, now)
    }

    fn sources(out: &StepOutput) -> Vec<(u32, u32, FecFlags)> {
        out.to_send
            .iter()
            .filter_map(|dg| {
                let d = Datagram::decode(dg).unwrap();
                let h = d.source?.header;
                Some((h.sn_source_start, h.sn_coded, d.fec.flags))
            })
            .collect()
    }

    /// The bug that wedged mstsc: the peer saw 9001 and 9003..=9006 but not 9002.
    /// `snSourceAck` is then 9006, which must not release 9002; it is resent at
    /// once, with a new `snCoded` and CWR.
    #[test]
    fn a_reported_gap_is_resent_at_once() {
        let (mut server, now) = server_with_in_flight(6);
        let ack = windows_ack(9006, FecFlags::CN, &[(true, 4), (false, 1), (true, 1)]);
        let out = server.step(now + 2, Some(&ack));
        assert_eq!(out.retransmits, 1);
        let resent = sources(&out);
        assert_eq!((resent[0].0, resent[0].1), (9002, 9007));
        assert!(resent[0].2.contains(FecFlags::CWR));
        assert_eq!(server.unacked.front().unwrap().seq, 9002);

        // Repeats of the same report neither resend it again nor cut the window again.
        let cwnd = server.congestion.cwnd;
        assert_eq!(cwnd, 44);
        let out = server.step(now + 3, Some(&ack));
        assert_eq!((out.retransmits, server.congestion.cwnd), (0, cwnd));

        // Once it arrives, everything is released.
        server.step(now + 4, Some(&windows_ack(9006, FecFlags::empty(), &[(true, 6)])));
        assert!(server.unacked.is_empty());
    }

    /// Reordering by one or two packets is not a loss.
    #[test]
    fn a_small_gap_waits() {
        let (mut server, now) = server_with_in_flight(6);
        let ack = windows_ack(9004, FecFlags::empty(), &[(true, 2), (false, 1), (true, 1)]);
        assert_eq!(server.step(now + 2, Some(&ack)).retransmits, 0);
        assert_eq!(server.unacked.len(), 5);
    }

    /// A retransmission that is lost as well is noticed from later packets,
    /// without waiting for the RTO.
    #[test]
    fn a_lost_retransmission_is_resent() {
        let (mut server, now) = server_with_in_flight(6);
        let gap = windows_ack(9006, FecFlags::empty(), &[(true, 5), (false, 1)]);
        assert_eq!(server.step(now + 2, Some(&gap)).retransmits, 1);
        let size = usize::from(server.cfg.mtu) - HEADERS_OVERHEAD;
        assert_eq!(server.enqueue(now + 3, &vec![7; 3 * size]).to_send.len(), 3);
        let gap = windows_ack(9009, FecFlags::empty(), &[(true, 8), (false, 1)]);
        let out = server.step(now + 5, Some(&gap));
        assert_eq!(sources(&out)[0].0, 9001);
    }

    /// Bytes captured from Windows: after one packet `snSourceAck` 1 with element
    /// 0x00, after four `snSourceAck` 4 with element 0x03 (count - 1). We write the
    /// same.
    #[test]
    fn ack_runs_are_count_minus_one() {
        let (mut server, now) = server_with_in_flight(4);
        let mut ack = 9004u32.to_be_bytes().to_vec();
        ack.extend([0x00, 0xc6, 0x00, 0x04, 0x00, 0x01, 0x03, 0xb5]);
        server.step(now, Some(&ack));
        assert!(server.unacked.is_empty());

        let (_client, mut server, now) = handshook();
        for (seq, element) in [(1001, 0x00), (1002, 0x01), (1003, 0x02)] {
            let out = server.step(now, Some(&data_with_ack(9000, seq, b"x")));
            assert_eq!(out.to_send[0][..4], seq.to_be_bytes());
            assert_eq!(out.to_send[0][8..11], [0, 1, element]);
        }
    }

    /// We report our own gaps the same way.
    #[test]
    fn our_ack_reports_a_gap() {
        let (_client, mut server, now) = handshook();
        server.step(now, Some(&data_with_ack(9000, 1001, b"x")));
        let out = server.step(now, Some(&data_with_ack(9000, 1004, b"x")));
        let ack = Datagram::decode(&out.to_send[0]).unwrap();
        assert_eq!(ack.fec.snd_source_ack, 1004);
        let runs: Vec<_> = ack
            .ack_vector
            .unwrap()
            .elements
            .iter()
            .map(|e| (e.state, e.run_length))
            .collect();
        assert_eq!(
            runs,
            [
                (VectorElementState::Received, 0),
                (VectorElementState::NotYetReceived, 1),
                (VectorElementState::Received, 0),
            ]
        );
    }

    /// When ACKs stop, an RTO resends a few of the oldest packets, not the whole
    /// window.
    #[test]
    fn an_rto_does_not_resend_the_whole_window() {
        let (mut server, now) = server_with_in_flight(40);
        let out = server.step(now + server.cfg.rto_ms, None);
        let seqs: Vec<u32> = sources(&out).iter().map(|s| s.0).collect();
        assert_eq!(seqs, [9001, 9002, 9003, 9004]);
        // The peer had them all along: one ACK clears everything.
        let ack = windows_ack(9040, FecFlags::empty(), &[(true, 40)]);
        server.step(now + server.cfg.rto_ms + 1, Some(&ack));
        assert!(server.unacked.is_empty());
    }

    /// The congestion window limits a burst and grows as ACKs arrive.
    #[test]
    fn the_congestion_window_limits_and_grows() {
        let (_client, mut server, now) = handshook();
        server.peer_recv_window = 1024;
        let out = server.enqueue(now, &vec![7; 200_000]);
        assert_eq!(out.to_send.len(), INITIAL_CWND);
        let ack = windows_ack(9010, FecFlags::empty(), &[(true, 10)]);
        let out = server.step(now + 1, Some(&ack));
        assert_eq!(out.to_send.len(), 2 * INITIAL_CWND);
    }

    /// MS-RDPEUDP 2.2.2.6: every 20 packets the sender says up to where it has
    /// been acknowledged.
    #[test]
    fn every_twentieth_packet_carries_an_ack_of_acks() {
        let (_client, mut server, now) = handshook();
        server.peer_recv_window = 1024;
        server.congestion.cwnd = 64;
        let mut resets = Vec::new();
        for i in 1..=40u32 {
            let out = server.enqueue(now, b"x");
            let d = Datagram::decode(&out.to_send[0]).unwrap();
            assert_eq!(d.source.unwrap().payload, b"x");
            if let Some(reset) = d.ack_of_acks {
                resets.push((i, reset));
            }
            server.step(now, Some(&windows_ack(9000 + i, FecFlags::empty(), &[(true, 1)])));
        }
        assert_eq!(resets, [(20, 9019), (40, 9039)]);
    }

    /// 20 s of 14 Mbit/s video at 60 frames a second over a 5 ms link that
    /// loses 2% each way: every frame arrives, and none waits long.
    #[test]
    fn video_over_a_lossy_link_keeps_flowing() {
        let (mut client, mut server, start) = handshook();
        server.peer_recv_window = 1024;
        client.cfg.recv_window = 1024;
        let frame = vec![7u8; 29_000];
        let mut rng = 7u64;
        let mut wire: VecDeque<(u64, bool, Vec<u8>)> = VecDeque::new();
        let mut sent_at = VecDeque::new();
        let (mut got, mut worst) = (0usize, 0);
        for now in start..start + 20_000 {
            let mut out = Vec::new();
            if (now - start).is_multiple_of(17) && now < start + 18_000 {
                sent_at.push_back(now);
                out = server.enqueue(now, &frame).to_send;
            }
            if now.is_multiple_of(75) {
                out.extend(server.step(now, None).to_send);
            }
            let mut back = Vec::new();
            while wire.front().is_some_and(|(at, ..)| *at <= now) {
                let (_, to_client, dg) = wire.pop_front().unwrap();
                if to_client {
                    let o = client.step(now, Some(&dg));
                    got += o.delivered.iter().map(Vec::len).sum::<usize>();
                    back.extend(o.to_send);
                } else {
                    out.extend(server.step(now, Some(&dg)).to_send);
                }
            }
            while got >= frame.len() {
                got -= frame.len();
                worst = worst.max(now - sent_at.pop_front().unwrap());
            }
            for (to_client, dgs) in [(true, out), (false, back)] {
                for dg in dgs {
                    if lcg(&mut rng) % 100 >= 2 {
                        wire.push_back((now + 5, to_client, dg));
                    }
                }
            }
        }
        assert!(sent_at.is_empty(), "{} frames never arrived", sent_at.len());
        assert!(worst < 200, "worst frame delay {worst} ms");
    }

    /// An ACK of something never sent is ignored.
    #[test]
    fn an_ack_beyond_what_was_sent_is_ignored() {
        let (mut server, now) = server_with_in_flight(3);
        server.step(now, Some(&windows_ack(9004, FecFlags::empty(), &[(true, 4)])));
        assert_eq!(server.unacked.len(), 3);
    }

    // ---- P2.2: lossy delivery mode (UdpFecL) -------------------------------

    fn cfg_lossy(initial_seq: u32) -> Config {
        Config {
            mode: DeliveryMode::Lossy,
            ..cfg(initial_seq)
        }
    }

    /// Drive a lossy client↔server pair to established. The handshake itself is
    /// mode-independent, so this mirrors [`handshook`] with the lossy config.
    fn handshook_lossy() -> (RdpeudpState, RdpeudpState, u64) {
        let mut client = RdpeudpState::new(Role::Client, cfg_lossy(1000));
        let mut server = RdpeudpState::new(Role::Server, cfg_lossy(9000));
        let mut now = 0;
        let o = client.start(now);
        for dg in o.to_send {
            let so = server.step(now, Some(&dg));
            for back in so.to_send {
                // The client's ACK of the SYN+ACK completes the server's open.
                for ack in client.step(now, Some(&back)).to_send {
                    server.step(now, Some(&ack));
                }
            }
        }
        now += 1;
        assert!(client.is_established() && server.is_established());
        (client, server, now)
    }

    /// Capture only the source-carrying (data) datagrams from a pump's output.
    fn data_only(to_send: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
        to_send
            .into_iter()
            .filter(|dg| {
                Datagram::decode(dg)
                    .map(|d| d.source.is_some())
                    .unwrap_or(false)
            })
            .collect()
    }

    /// Lossy mode delivers a source payload on arrival even when it's ahead of the
    /// expected sequence — no in-order head-of-line blocking. Fed in reverse, every
    /// packet but the first is a gap, yet each is delivered immediately.
    #[test]
    fn lossy_delivers_out_of_order_on_arrival_no_hol() {
        let (mut client, mut server, now) = handshook_lossy();
        // ~2500 bytes over a 1132-MTU link → multiple source packets.
        let msg: Vec<u8> = b"abcdefghij".iter().copied().cycle().take(2500).collect();
        let data = data_only(client.enqueue(now, &msg).to_send);
        assert!(data.len() >= 2, "message must span multiple source packets");

        let mut delivered: Vec<Vec<u8>> = Vec::new();
        for (i, dg) in data.iter().rev().enumerate() {
            let so = server.step(now, Some(dg));
            if i == 0 {
                // The highest-seq packet arrives first (a gap from recv_next). Lossy
                // hands it up immediately; reliable would buffer it (see the control
                // test below).
                assert_eq!(
                    so.delivered.len(),
                    1,
                    "lossy delivers the out-of-order head on arrival (no HOL)"
                );
            }
            delivered.extend(so.delivered);
        }
        // Every chunk arrived (in reverse); un-reversing reconstructs the message.
        let reassembled: Vec<u8> = delivered.iter().rev().flatten().copied().collect();
        assert_eq!(reassembled, msg, "all payloads delivered, none dropped");
    }

    /// Control: the reliable machine buffers a future (out-of-order) source packet
    /// instead of delivering it — the HOL behavior lossy mode deliberately avoids.
    #[test]
    fn reliable_buffers_out_of_order_head() {
        let (mut client, mut server, now) = handshook();
        let msg: Vec<u8> = b"abcdefghij".iter().copied().cycle().take(2500).collect();
        let data = data_only(client.enqueue(now, &msg).to_send);
        assert!(data.len() >= 2);
        // Feed the highest-seq packet first: reliable buffers it, delivers nothing.
        let so = server.step(now, Some(data.last().unwrap()));
        assert!(
            so.delivered.is_empty(),
            "reliable buffers the future packet (HOL) until the gap fills"
        );
    }

    /// Lossy mode sends each source packet exactly once — no RTO retransmit, ever,
    /// even when the peer never ACKs. (Reliable would resend; see
    /// `retransmit_counter_reports_rto_resends`.)
    #[test]
    fn lossy_sender_sends_once_never_retransmits() {
        let (_client, mut server, now) = handshook_lossy();
        let rto = server.cfg.rto_ms;

        let out = server.enqueue(now, b"a lossy audio access unit");
        assert!(!out.to_send.is_empty(), "data goes on the wire once");
        assert_eq!(out.retransmits, 0, "first send is not a retransmit");

        // No ACK ever arrives. A reliable sender would resend on RTO; lossy must not.
        let out = server.step(now + rto, None);
        assert_eq!(out.retransmits, 0, "lossy never retransmits");
        assert!(out.to_send.is_empty(), "no resend on RTO in lossy mode");

        let out = server.step(now + rto * 10, None);
        assert_eq!(out.retransmits, 0);
        assert!(out.to_send.is_empty(), "still no resend much later");
    }

    /// Drive a lossy pair to established with `duplicate_lossy_sends` set on the
    /// server, so its data emissions are 1+1 redundant.
    fn handshook_lossy_dup() -> (RdpeudpState, RdpeudpState, u64) {
        let mut client = RdpeudpState::new(Role::Client, cfg_lossy(1000));
        let mut server = RdpeudpState::new(
            Role::Server,
            Config {
                duplicate_lossy_sends: true,
                ..cfg_lossy(9000)
            },
        );
        let mut now = 0;
        let o = client.start(now);
        for dg in o.to_send {
            let so = server.step(now, Some(&dg));
            for back in so.to_send {
                // The client's ACK of the SYN+ACK completes the server's open.
                for ack in client.step(now, Some(&back)).to_send {
                    server.step(now, Some(&ack));
                }
            }
        }
        now += 1;
        assert!(client.is_established() && server.is_established());
        (client, server, now)
    }

    /// P2.3 FEC pivot: with `duplicate_lossy_sends`, each source datagram is emitted
    /// twice — byte-identical, same sequence number — a 1+1 repetition code so an
    /// independent-loss link costs us only at p². De-duplication of the surviving
    /// copy is the **upper layer's** job, not the transport's: in production the
    /// payload is a DTLS record and mstsc's DTLS anti-replay window drops the
    /// identical-bytes duplicate (the same self-dedup property `recv_source`'s lossy
    /// branch relies on — see the control test `lossy_receiver_does_not_dedup`).
    #[test]
    fn lossy_duplicate_sends_emits_each_source_twice_byte_identical() {
        let (_client, mut server, now) = handshook_lossy_dup();
        // Small enough to be a single source packet, so the duplication is exact.
        let data = data_only(server.enqueue(now, b"one aac access unit").to_send);
        assert_eq!(
            data.len(),
            2,
            "one source packet shipped as two identical copies"
        );
        assert_eq!(
            data[0], data[1],
            "the duplicate is byte-identical (same seq, same payload)"
        );
    }

    /// Documents *why* duplication is safe only because the upper layer dedups: the
    /// lossy receiver itself intentionally does NOT — it delivers every arrival
    /// (no buffering/ordering is the whole point). So at the wire a duplicate seq is
    /// delivered twice; the DTLS replay window above it drops the copy in production.
    #[test]
    fn lossy_receiver_does_not_dedup() {
        let (mut client, mut recv, now) = handshook_lossy();
        let data = data_only(client.enqueue(now, b"one aac access unit").to_send);
        let first = recv.step(now, Some(&data[0]));
        assert_eq!(first.delivered.len(), 1, "first copy delivers the payload");
        let second = recv.step(now, Some(&data[0]));
        assert_eq!(
            second.delivered.len(),
            1,
            "the transport re-delivers the duplicate — dedup is the upper (DTLS) layer's job"
        );
    }

    /// Control: without the flag a lossy sender emits each source packet once
    /// (the default, byte-identical to every existing caller).
    #[test]
    fn lossy_without_duplicate_flag_sends_once() {
        let (_client, mut server, now) = handshook_lossy();
        let data = data_only(server.enqueue(now, b"one aac access unit").to_send);
        assert_eq!(data.len(), 1, "no duplication when the flag is off");
    }

    /// The flag is lossy-only: a reliable sender never duplicates (it has RTO
    /// retransmit instead), even if the flag is somehow set.
    #[test]
    fn reliable_ignores_duplicate_flag() {
        let mut client = RdpeudpState::new(Role::Client, cfg(1000));
        let mut server = RdpeudpState::new(
            Role::Server,
            Config {
                duplicate_lossy_sends: true,
                ..cfg(9000)
            },
        );
        let mut now = 0;
        let o = client.start(now);
        for dg in o.to_send {
            let so = server.step(now, Some(&dg));
            for back in so.to_send {
                // The client's ACK of the SYN+ACK completes the server's open.
                for ack in client.step(now, Some(&back)).to_send {
                    server.step(now, Some(&ack));
                }
            }
        }
        now += 1;
        let data = data_only(server.enqueue(now, b"reliable payload").to_send);
        assert_eq!(data.len(), 1, "reliable mode never duplicates");
    }

    // ------------------------------------------------------------------------
    // Property tests (proptest): randomized adversarial scheduling + shrinking.
    //
    // The hand-written `delivers_under_loss_reorder_dup` above samples four
    // fixed LCG seeds. These instead draw the whole parameter space — loss rate,
    // reorder depth, duplication, receive window, message size, and (crucially)
    // initial sequence numbers near the u32 wrap — and SHRINK any failure to a
    // minimal counterexample. They also assert two invariants the fixed-seed
    // test never checks: reliable delivery is an in-order prefix at EVERY step
    // (not just at the end), and the in-flight window never exceeds the peer's
    // advertised receive window.
    // ------------------------------------------------------------------------

    use proptest::prelude::*;

    /// Seeded LCG → a u32 stream (same generator family as the fixed-seed sim).
    fn lcg(state: &mut u64) -> u32 {
        *state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (*state >> 33) as u32
    }

    /// Drive a reliable client→server transfer of `msg` over a link that drops
    /// (`loss_permille`), occasionally duplicates, and delays up to `reorder_max`
    /// ticks, scheduled by `seed`. Returns `Ok(())` iff every invariant held and
    /// the whole message was delivered in order; `Err(reason)` otherwise.
    #[allow(clippy::too_many_arguments)]
    fn run_reliable_sim(
        msg: &[u8],
        client_isn: u32,
        server_isn: u32,
        recv_window: u16,
        rto_ms: u64,
        loss_permille: u32,
        reorder_max: u64,
        seed: u64,
    ) -> Result<(), String> {
        let mk = |isn| Config {
            recv_window,
            mtu: 1132,
            initial_seq: isn,
            rto_ms,
            mode: DeliveryMode::Reliable,
            duplicate_lossy_sends: false,
            keepalive_ms: 0,
        };
        let mut client = RdpeudpState::new(Role::Client, mk(client_isn));
        let mut server = RdpeudpState::new(Role::Server, mk(server_isn));

        let mut now = 0u64;
        // Handshake on a clean link (handshake-under-loss is a separate concern).
        let o = client.start(now);
        for dg in o.to_send {
            let so = server.step(now, Some(&dg));
            for back in so.to_send {
                // The client's ACK of the SYN+ACK completes the server's open.
                for ack in client.step(now, Some(&back)).to_send {
                    server.step(now, Some(&ack));
                }
            }
        }
        now += 1;
        if !(client.is_established() && server.is_established()) {
            return Err("handshake did not establish".into());
        }

        let window_ok = |c: &RdpeudpState| -> Result<(), String> {
            if c.unacked.len() > c.peer_recv_window as usize {
                Err(format!(
                    "send window overflow: unacked {} > peer_recv_window {}",
                    c.unacked.len(),
                    c.peer_recv_window
                ))
            } else {
                Ok(())
            }
        };

        let mut rng = seed | 1;
        // In-flight datagrams as (deliver_at_tick, bytes).
        let mut c2s: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut s2c: Vec<(u64, Vec<u8>)> = Vec::new();

        let first = client.enqueue(now, msg);
        window_ok(&client)?;
        for dg in first.to_send {
            c2s.push((now, dg));
        }

        let mut delivered: Vec<u8> = Vec::new();
        let budget = 300_000usize;
        for _ in 0..budget {
            if delivered.len() >= msg.len() && c2s.is_empty() && s2c.is_empty() {
                break;
            }

            // client → server
            let (due, held): (Vec<_>, Vec<_>) = c2s.into_iter().partition(|(t, _)| *t <= now);
            c2s = held;
            for (_, dg) in due {
                if u64::from(lcg(&mut rng)) % 1000 < u64::from(loss_permille) {
                    continue;
                }
                let times = if lcg(&mut rng) % 1000 < 50 { 2 } else { 1 };
                for _ in 0..times {
                    let so = server.step(now, Some(&dg));
                    for p in so.delivered {
                        delivered.extend_from_slice(&p);
                        // INVARIANT: reliable is in-order + exactly-once, so the
                        // delivered byte-stream is always a prefix of msg.
                        if !msg.starts_with(&delivered) {
                            return Err(format!(
                                "out-of-order/duplicate/corrupt delivery at len {}",
                                delivered.len()
                            ));
                        }
                    }
                    for back in so.to_send {
                        let delay = u64::from(lcg(&mut rng)) % (reorder_max + 1);
                        s2c.push((now + delay, back));
                    }
                }
            }

            // server → client (acks)
            let (due, held): (Vec<_>, Vec<_>) = s2c.into_iter().partition(|(t, _)| *t <= now);
            s2c = held;
            for (_, dg) in due {
                if u64::from(lcg(&mut rng)) % 1000 < u64::from(loss_permille) {
                    continue;
                }
                let co = client.step(now, Some(&dg));
                window_ok(&client)?;
                for back in co.to_send {
                    let delay = u64::from(lcg(&mut rng)) % (reorder_max + 1);
                    c2s.push((now + delay, back));
                }
            }

            now += 1;
            // Periodic timer tick: fires RTO retransmits + drains any window that
            // re-opened as acks arrived.
            if now.is_multiple_of(50) {
                let ct = client.step(now, None);
                window_ok(&client)?;
                for dg in ct.to_send {
                    c2s.push((now, dg));
                }
                for dg in server.step(now, None).to_send {
                    s2c.push((now, dg));
                }
            }
        }

        if delivered != msg {
            return Err(format!(
                "did not converge: delivered {} of {} bytes",
                delivered.len(),
                msg.len()
            ));
        }
        Ok(())
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

        /// Reliable transfer survives random loss/reorder/dup AND keeps both
        /// invariants (in-order prefix at every step; window never exceeds the
        /// peer's advertised window), across the full sequence-number space.
        #[test]
        fn prop_reliable_in_order_under_adversary(
            msg in proptest::collection::vec(any::<u8>(), 0..6000),
            client_isn in prop_oneof![Just(u32::MAX - 3), Just(u32::MAX), 0u32..16, any::<u32>()],
            server_isn in any::<u32>(),
            recv_window in 1u16..=16,
            rto_ms in 40u64..=300,
            loss_permille in 0u32..=250,
            reorder_max in 0u64..=3,
            seed in any::<u64>(),
        ) {
            match run_reliable_sim(
                &msg, client_isn, server_isn, recv_window, rto_ms, loss_permille, reorder_max, seed,
            ) {
                Ok(()) => {}
                Err(e) => prop_assert!(false, "{e}"),
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 48, ..ProptestConfig::default() })]

        /// Lossy mode delivers every payload in order on a clean link and NEVER
        /// retransmits (no `unacked`, so the RTO loop is always a no-op).
        #[test]
        fn prop_lossy_clean_link_delivers_in_order_never_retransmits(
            msg in proptest::collection::vec(any::<u8>(), 1..4000),
            recv_window in 1u16..=16,
        ) {
            let mk = |isn| Config {
                recv_window,
                mtu: 1132,
                initial_seq: isn,
                rto_ms: 50,
                mode: DeliveryMode::Lossy,
                duplicate_lossy_sends: false,
                keepalive_ms: 0,
            };
            let mut client = RdpeudpState::new(Role::Client, mk(1000));
            let mut server = RdpeudpState::new(Role::Server, mk(9000));
            let mut now = 0u64;
            let o = client.start(now);
            for dg in o.to_send {
                let so = server.step(now, Some(&dg));
                for back in so.to_send {
                    // The client's ACK of the SYN+ACK completes the server's open.
                    for ack in client.step(now, Some(&back)).to_send {
                        server.step(now, Some(&ack));
                    }
                }
            }
            now += 1;
            prop_assert!(client.is_established() && server.is_established());

            let out = client.enqueue(now, &msg);
            let mut retransmits = out.retransmits;
            let mut delivered: Vec<u8> = Vec::new();
            let mut wire = out.to_send;
            for _ in 0..4000 {
                if wire.is_empty() {
                    break;
                }
                let mut next = Vec::new();
                for dg in wire.drain(..) {
                    let so = server.step(now, Some(&dg));
                    retransmits += so.retransmits;
                    for p in so.delivered {
                        delivered.extend_from_slice(&p);
                    }
                    for back in so.to_send {
                        let co = client.step(now, Some(&back));
                        retransmits += co.retransmits;
                        next.extend(co.to_send);
                    }
                }
                now += 1;
                wire = next;
            }
            prop_assert_eq!(retransmits, 0, "lossy mode must never retransmit");
            prop_assert_eq!(delivered, msg, "clean lossy link delivers every payload in order");
        }
    }

    /// Deterministic boundary: ISN near u32::MAX so `send_next` wraps past 0
    /// mid-transfer (~8 source packets), exercising `seq_leq`'s wrap logic in
    /// both `process_ack` and source reassembly on a clean link.
    #[test]
    fn delivers_across_seq_wraparound() {
        let msg: Vec<u8> = (0..8000u32).map(|i| (i % 251) as u8).collect();
        let res = run_reliable_sim(
            &msg,
            u32::MAX - 2, // SYN at MAX-2 → first data MAX-1, then MAX, 0, 1, ...
            0x1234,
            8,
            100,
            0, // no loss — isolate the wrap arithmetic
            0,
            1,
        );
        assert!(res.is_ok(), "{}", res.err().unwrap());
    }
}
