//! Repairs the captured packet stream before the sniffer sees it.
//!
//! The sniffer reassembles the game's KCP stream with a stock KCP receiver. A receiver waits for
//! a missing segment to be retransmitted, but a capture that missed one (pktmon drops frames
//! under load, typically while a scene loads) never gets it: the real peer already has it. From
//! then on that direction stays silent for the rest of the session.
//!
//! This stage sits in front of the sniffer and hands it a stream that cannot stall: only whole
//! messages, in order, renumbered so no sequence number is ever missing. A message that lost a
//! segment is dropped; whether a segment is lost for good is told by the other direction's
//! acknowledgements. The sniffer itself is left exactly as upstream has it.
//!
//! It also gives every frame an Ethernet header, since the sniffer reads nothing else, while
//! adapters without a link layer (VPN / TUN devices) deliver bare IP packets.

use std::collections::BTreeMap;

use crate::capture::PORT_RANGE;

/// conv(4) token(4) cmd(1) frg(1) wnd(2) ts(4) sn(4) una(4) len(4), then 4 bytes the game adds.
const KCP_HEADER_LEN: usize = 32;
const KCP_CMD_PUSH: u8 = 81;
/// A payload this short is connection control (handshake, disconnect), not KCP.
const CONTROL_MAX_LEN: usize = 20;
const HANDSHAKE_REQUEST: u32 = 0xFF;

const ETHERNET_HEADER_LEN: usize = 14;
const ETHERTYPE_IPV4: [u8; 2] = [0x08, 0x00];
const ETHERTYPE_IPV6: [u8; 2] = [0x86, 0xDD];
const ETHERTYPE_VLAN: [u8; 2] = [0x81, 0x00];
const IP_PROTOCOL_UDP: u8 = 17;

/// The client's port in the frames this stage writes. Any port that is not the game's will do.
const CLIENT_PORT: u16 = 40000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// Client to server.
    Sent,
    /// Server to client.
    Received,
}

/// A frame ready for the sniffer.
#[derive(Debug)]
pub struct Repaired {
    pub direction: Direction,
    pub frame: Vec<u8>,
}

/// An IP packet as an Ethernet frame, for adapters that deliver packets without a link layer.
/// Only pktmon, the capture of Windows, hands such packets over.
#[cfg(any(windows, test))]
pub fn with_ethernet_header(packet: &[u8]) -> Vec<u8> {
    let ether_type = match packet.first().map(|byte| byte >> 4) {
        Some(6) => ETHERTYPE_IPV6,
        _ => ETHERTYPE_IPV4,
    };
    let mut frame = Vec::with_capacity(ETHERNET_HEADER_LEN + packet.len());
    frame.extend_from_slice(&[0u8; 12]);
    frame.extend_from_slice(&ether_type);
    frame.extend_from_slice(packet);
    frame
}

struct Udp<'a> {
    source: u16,
    destination: u16,
    payload: &'a [u8],
}

fn read_u16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn parse_udp(frame: &[u8]) -> Option<Udp<'_>> {
    let mut ether_type: [u8; 2] = frame.get(12..14)?.try_into().ok()?;
    let mut ip = frame.get(ETHERNET_HEADER_LEN..)?;
    if ether_type == ETHERTYPE_VLAN {
        ether_type = ip.get(2..4)?.try_into().ok()?;
        ip = ip.get(4..)?;
    }

    let udp = if ether_type == ETHERTYPE_IPV4 {
        let header_len = usize::from(ip.first()? & 0x0f) * 4;
        if *ip.get(9)? != IP_PROTOCOL_UDP {
            return None;
        }
        // The total length leaves out any padding the link layer added.
        let total_len = usize::from(read_u16(ip, 2)?);
        ip.get(header_len..total_len.max(header_len).min(ip.len()))?
    } else if ether_type == ETHERTYPE_IPV6 {
        if *ip.get(6)? != IP_PROTOCOL_UDP {
            return None;
        }
        ip.get(40..)?
    } else {
        return None;
    };

    let len = usize::from(read_u16(udp, 4)?);
    Some(Udp {
        source: read_u16(udp, 0)?,
        destination: read_u16(udp, 2)?,
        payload: udp.get(8..len.max(8).min(udp.len()))?,
    })
}

fn is_game_port(port: u16) -> bool {
    port == PORT_RANGE.0 || port == PORT_RANGE.1
}

fn ipv4_checksum(header: &[u8]) -> u16 {
    let mut sum: u32 = header
        .chunks(2)
        .map(|pair| u32::from(u16::from_be_bytes([pair[0], pair[1]])))
        .sum();
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// An Ethernet/IPv4/UDP frame around a payload, travelling in `direction`.
fn udp_frame(direction: Direction, payload: &[u8]) -> Vec<u8> {
    let (source, destination) = match direction {
        Direction::Sent => (CLIENT_PORT, PORT_RANGE.0),
        Direction::Received => (PORT_RANGE.0, CLIENT_PORT),
    };
    let udp_len = 8 + payload.len();

    let mut ip = [0u8; 20];
    ip[0] = 0x45;
    ip[2..4].copy_from_slice(&((20 + udp_len) as u16).to_be_bytes());
    ip[8] = 64;
    ip[9] = IP_PROTOCOL_UDP;
    ip[12..16].copy_from_slice(&[10, 0, 0, 1]);
    ip[16..20].copy_from_slice(&[10, 0, 0, 2]);
    let checksum = ipv4_checksum(&ip);
    ip[10..12].copy_from_slice(&checksum.to_be_bytes());

    let mut frame = Vec::with_capacity(ETHERNET_HEADER_LEN + 20 + udp_len);
    frame.extend_from_slice(&[0u8; 12]);
    frame.extend_from_slice(&ETHERTYPE_IPV4);
    frame.extend_from_slice(&ip);
    frame.extend_from_slice(&source.to_be_bytes());
    frame.extend_from_slice(&destination.to_be_bytes());
    frame.extend_from_slice(&(udp_len as u16).to_be_bytes());
    frame.extend_from_slice(&[0, 0]);
    frame.extend_from_slice(payload);
    frame
}

fn kcp_segment(conv: u32, sn: u32, frg: u8, una: u32, data: &[u8]) -> Vec<u8> {
    let mut segment = Vec::with_capacity(KCP_HEADER_LEN + data.len());
    segment.extend_from_slice(&conv.to_le_bytes());
    segment.extend_from_slice(&[0u8; 4]);
    segment.push(KCP_CMD_PUSH);
    segment.push(frg);
    segment.extend_from_slice(&1024u16.to_le_bytes());
    segment.extend_from_slice(&[0u8; 4]);
    segment.extend_from_slice(&sn.to_le_bytes());
    segment.extend_from_slice(&una.to_le_bytes());
    segment.extend_from_slice(&(data.len() as u32).to_le_bytes());
    segment.extend_from_slice(&[0u8; 4]);
    segment.extend_from_slice(data);
    segment
}

struct Segment {
    /// Fragments still to come in this message; 0 on its last segment.
    frg: u8,
    data: Vec<u8>,
}

/// One direction of the stream.
#[derive(Default)]
struct Stream {
    /// The connection's id, from the first segment after the handshake.
    conv: Option<u32>,
    /// Sequence number of the next segment to take.
    next_sn: u32,
    /// One past the highest sequence number seen: the most the peer can have acknowledged.
    seen_end: u32,
    /// Segments that arrived ahead of `next_sn`.
    pending: BTreeMap<u32, Segment>,
    /// The fragments so far of the message being collected.
    message: Vec<Segment>,
    /// Set after a loss until the end of the damaged message has gone by.
    skipping: bool,
    /// Sequence number of the next segment handed on.
    out_sn: u32,
    lost: u64,
}

impl Stream {
    /// Starts over for a new connection. The count of lost packets goes on.
    fn restart(&mut self) {
        *self = Stream {
            lost: self.lost,
            ..Stream::default()
        };
    }

    fn insert(&mut self, conv: u32, sn: u32, frg: u8, data: &[u8]) {
        if *self.conv.get_or_insert(conv) != conv {
            // A stray packet of some other connection.
            return;
        }
        self.seen_end = self.seen_end.max(sn.wrapping_add(1));
        // Anything older has been handed on already; pktmon also reports every frame several
        // times, so most segments arrive more than once.
        if sn >= self.next_sn {
            self.pending.entry(sn).or_insert_with(|| Segment {
                frg,
                data: data.to_vec(),
            });
        }
    }

    /// Takes every segment that is next in sequence. Returns the messages they complete.
    fn drain(&mut self) -> Vec<Vec<Segment>> {
        let mut messages = Vec::new();
        while let Some(segment) = self.pending.remove(&self.next_sn) {
            self.next_sn = self.next_sn.wrapping_add(1);

            if self.skipping {
                self.skipping = segment.frg != 0;
                continue;
            }

            let last = segment.frg == 0;
            self.message.push(segment);
            if last {
                messages.push(std::mem::take(&mut self.message));
            }
        }
        messages
    }

    /// Notes that the real receiver has every segment below `una`.
    ///
    /// The capture sees a frame no later than its receiver does, so a segment below `una` that
    /// has not shown up by now never will. Returns the messages this frees up.
    fn acknowledged(&mut self, una: u32) -> Vec<Vec<Segment>> {
        // The peer cannot have acknowledged what was never sent; a larger value is corrupt.
        let una = una.min(self.seen_end);

        let mut messages = Vec::new();
        loop {
            messages.extend(self.drain());
            if self.next_sn >= una {
                break;
            }

            // `next_sn` is missing and acknowledged: skip to the next segment that did arrive.
            let resume = match self.pending.keys().next() {
                Some(&first) if first < una => first,
                _ => una,
            };
            tracing::warn!(
                from = self.next_sn,
                to = resume,
                "segments lost by the capture"
            );
            self.lost += u64::from(resume - self.next_sn);
            self.next_sn = resume;
            self.message.clear();
            // What follows may be the tail of the message the lost segment belonged to. There
            // is no telling a tail from a fresh message, so everything up to the next message
            // boundary goes.
            self.skipping = true;
        }
        messages
    }

    /// The frames of whole messages, renumbered without gaps.
    fn frames(&mut self, direction: Direction, messages: Vec<Vec<Segment>>) -> Vec<Repaired> {
        let conv = self.conv.unwrap_or_default();
        let mut frames = Vec::new();
        for segment in messages.into_iter().flatten() {
            let payload = kcp_segment(conv, self.out_sn, segment.frg, 0, &segment.data);
            self.out_sn = self.out_sn.wrapping_add(1);
            frames.push(Repaired {
                direction,
                frame: udp_frame(direction, &payload),
            });
        }
        frames
    }
}

#[derive(Default)]
pub struct Conditioner {
    /// Whether the start of a connection has been seen. A connection picked up midway cannot
    /// be decrypted, and its stream would look like one long loss: it is left out whole.
    connected: bool,
    sent: Stream,
    received: Stream,
}

impl Conditioner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Packets the capture never saw, as (client to server, server to client). The commands
    /// they carried are missing; everything else got through.
    pub fn lost_packets(&self) -> (u64, u64) {
        (self.sent.lost, self.received.lost)
    }

    /// Takes a captured frame and returns the frames to give the sniffer, in order. A frame
    /// can release messages of the other direction, so each one says which way it travels.
    pub fn push(&mut self, frame: &[u8]) -> Vec<Repaired> {
        let Some(udp) = parse_udp(frame) else {
            return Vec::new();
        };
        let direction = if is_game_port(udp.source) {
            Direction::Received
        } else if is_game_port(udp.destination) {
            Direction::Sent
        } else {
            return Vec::new();
        };

        if udp.payload.len() <= CONTROL_MAX_LEN {
            // The sniffer reads the first four bytes of these without checking for them.
            let Some(code) = udp.payload.get(..4) else {
                return Vec::new();
            };
            if u32::from_be_bytes(code.try_into().unwrap()) == HANDSHAKE_REQUEST {
                self.connected = true;
                self.sent.restart();
                self.received.restart();
            }
            return vec![Repaired {
                direction,
                frame: udp_frame(direction, udp.payload),
            }];
        }
        if !self.connected {
            return Vec::new();
        }

        let (stream, other, other_direction) = match direction {
            Direction::Sent => (&mut self.sent, &mut self.received, Direction::Received),
            Direction::Received => (&mut self.received, &mut self.sent, Direction::Sent),
        };

        let mut peer_una: Option<u32> = None;
        let mut rest = udp.payload;
        while rest.len() >= KCP_HEADER_LEN {
            let word = |at: usize| u32::from_le_bytes(rest[at..at + 4].try_into().unwrap());
            let len = word(24) as usize;
            let Some(data) = rest.get(KCP_HEADER_LEN..KCP_HEADER_LEN + len) else {
                break;
            };
            let una = word(20);
            peer_una = Some(peer_una.map_or(una, |seen| seen.max(una)));
            if rest[8] == KCP_CMD_PUSH {
                stream.insert(word(0), word(16), rest[9], data);
            }
            rest = &rest[KCP_HEADER_LEN + len..];
        }

        let messages = stream.drain();
        let mut frames = stream.frames(direction, messages);
        // The acknowledgement in this frame tells the other direction which of its missing
        // segments are gone for good, which can release messages waiting behind them.
        if let Some(una) = peer_una {
            let released = other.acknowledged(una);
            frames.extend(other.frames(other_direction, released));
        }
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONV: u32 = 0x1122_3344;

    /// A message as the frames the game would send it in: one segment per `mss` bytes, the
    /// sequence numbers counting on from `first_sn`.
    fn message_frames(
        direction: Direction,
        first_sn: u32,
        una: u32,
        data: &[u8],
        mss: usize,
    ) -> Vec<Vec<u8>> {
        let chunks: Vec<&[u8]> = data.chunks(mss).collect();
        chunks
            .iter()
            .enumerate()
            .map(|(index, chunk)| {
                let frg = (chunks.len() - 1 - index) as u8;
                let segment = kcp_segment(CONV, first_sn + index as u32, frg, una, chunk);
                udp_frame(direction, &segment)
            })
            .collect()
    }

    fn handshake_frame() -> Vec<u8> {
        let mut payload = HANDSHAKE_REQUEST.to_be_bytes().to_vec();
        payload.extend_from_slice(&[0u8; 16]);
        udp_frame(Direction::Sent, &payload)
    }

    /// A conditioner that has seen a connection start.
    fn connected() -> Conditioner {
        let mut conditioner = Conditioner::new();
        conditioner.push(&handshake_frame());
        conditioner
    }

    /// (direction, sequence number, fragments to come, data) of every segment in the frames.
    fn segments(frames: &[Repaired]) -> Vec<(Direction, u32, u8, Vec<u8>)> {
        frames
            .iter()
            .map(|repaired| {
                let payload = parse_udp(&repaired.frame).unwrap().payload;
                let sn = u32::from_le_bytes(payload[16..20].try_into().unwrap());
                (
                    repaired.direction,
                    sn,
                    payload[9],
                    payload[KCP_HEADER_LEN..].to_vec(),
                )
            })
            .collect()
    }

    fn push_all(conditioner: &mut Conditioner, frames: &[Vec<u8>]) -> Vec<Repaired> {
        frames
            .iter()
            .flat_map(|frame| conditioner.push(frame))
            .collect()
    }

    #[test]
    fn whole_messages_pass_in_order_whatever_order_they_arrive_in() {
        let mut conditioner = connected();
        let first = message_frames(Direction::Received, 0, 0, &[1u8; 250], 100);
        let second = message_frames(Direction::Received, 3, 0, &[2u8; 40], 100);

        // Out of order, and every frame twice as pktmon reports them.
        let arriving = [
            first[1].clone(),
            second[0].clone(),
            first[0].clone(),
            first[0].clone(),
            first[2].clone(),
            first[2].clone(),
        ];
        let out = segments(&push_all(&mut conditioner, &arriving));

        assert_eq!(
            out,
            [
                (Direction::Received, 0, 2, vec![1u8; 100]),
                (Direction::Received, 1, 1, vec![1u8; 100]),
                (Direction::Received, 2, 0, vec![1u8; 50]),
                (Direction::Received, 3, 0, vec![2u8; 40]),
            ]
        );
        assert_eq!(conditioner.lost_packets(), (0, 0));
    }

    #[test]
    fn a_message_with_a_lost_segment_is_dropped_and_the_rest_renumbered() {
        let mut conditioner = connected();
        let whole = message_frames(Direction::Received, 0, 0, &[1u8; 10], 100);
        let damaged = message_frames(Direction::Received, 1, 0, &[2u8; 250], 100);
        let after = message_frames(Direction::Received, 4, 0, &[3u8; 10], 100);

        let mut out = push_all(&mut conditioner, &whole);
        // The middle segment of the second message never reaches the capture.
        out.extend(push_all(
            &mut conditioner,
            &[damaged[0].clone(), damaged[2].clone()],
        ));
        out.extend(push_all(&mut conditioner, &after));
        // Nothing past the gap can be handed on while the segment may still come.
        assert_eq!(segments(&out).len(), 1);

        // The client acknowledges everything up to 5: the segment was delivered to it, so it
        // will not be sent again. Its own message comes first, then what this released.
        let ack = message_frames(Direction::Sent, 0, 5, &[9u8; 4], 100);
        let out = segments(&push_all(&mut conditioner, &ack));
        assert_eq!(
            out,
            [
                (Direction::Sent, 0, 0, vec![9u8; 4]),
                (Direction::Received, 1, 0, vec![3u8; 10]),
            ]
        );
        assert_eq!(conditioner.lost_packets(), (0, 1));
    }

    #[test]
    fn a_handshake_starts_both_directions_over() {
        let mut conditioner = connected();
        // Two messages, the first of which the capture misses.
        push_all(
            &mut conditioner,
            &message_frames(Direction::Received, 1, 0, &[1u8; 10], 100),
        );
        push_all(
            &mut conditioner,
            &message_frames(Direction::Sent, 0, 2, &[9u8; 4], 100),
        );
        assert_eq!(conditioner.lost_packets(), (0, 1));

        // The handshake itself goes on to the sniffer, which starts over on it too.
        let out = conditioner.push(&handshake_frame());
        assert_eq!(out.len(), 1);
        assert_eq!(parse_udp(&out[0].frame).unwrap().payload.len(), 20);

        // The new connection numbers its segments from zero again.
        let out = segments(&push_all(
            &mut conditioner,
            &message_frames(Direction::Received, 0, 0, &[2u8; 10], 100),
        ));
        assert_eq!(out, [(Direction::Received, 0, 0, vec![2u8; 10])]);
        // What was lost before stays counted.
        assert_eq!(conditioner.lost_packets(), (0, 1));
    }

    #[test]
    fn a_connection_whose_start_was_not_captured_is_left_out() {
        // The capture began with the game already connected: the stream is thousands of
        // segments in, and none of it can be decrypted without the connection's start.
        let mut conditioner = Conditioner::new();
        let out = push_all(
            &mut conditioner,
            &message_frames(Direction::Received, 5000, 0, &[1u8; 10], 100),
        );
        let ack = message_frames(Direction::Sent, 700, 5001, &[9u8; 4], 100);
        assert!(out.is_empty() && push_all(&mut conditioner, &ack).is_empty());
        // Nothing was lost: it was never the capture's to see.
        assert_eq!(conditioner.lost_packets(), (0, 0));

        // The game reconnects, and from there on everything passes.
        conditioner.push(&handshake_frame());
        let out = segments(&push_all(
            &mut conditioner,
            &message_frames(Direction::Received, 0, 0, &[2u8; 10], 100),
        ));
        assert_eq!(out, [(Direction::Received, 0, 0, vec![2u8; 10])]);
    }

    #[test]
    fn a_stray_packet_of_another_connection_is_ignored() {
        let mut conditioner = connected();
        let mut out = push_all(
            &mut conditioner,
            &message_frames(Direction::Sent, 0, 0, &[1u8; 10], 100),
        );
        let stray = kcp_segment(CONV + 1, 1, 0, 0, &[8u8; 10]);
        out.extend(conditioner.push(&udp_frame(Direction::Sent, &stray)));
        out.extend(push_all(
            &mut conditioner,
            &message_frames(Direction::Sent, 1, 0, &[2u8; 10], 100),
        ));

        assert_eq!(
            segments(&out),
            [
                (Direction::Sent, 0, 0, vec![1u8; 10]),
                (Direction::Sent, 1, 0, vec![2u8; 10]),
            ]
        );
    }

    #[test]
    fn a_bare_ip_packet_reads_the_same_with_a_header_added() {
        let frame = message_frames(Direction::Sent, 0, 0, &[7u8; 10], 100).remove(0);
        let framed = with_ethernet_header(&frame[ETHERNET_HEADER_LEN..]);

        let mut conditioner = connected();
        let out = segments(&conditioner.push(&framed));
        assert_eq!(out, [(Direction::Sent, 0, 0, vec![7u8; 10])]);
    }

    #[test]
    fn what_is_not_game_traffic_is_left_out() {
        let mut conditioner = connected();
        assert!(conditioner.push(&[]).is_empty());
        assert!(conditioner.push(&[0u8; 60]).is_empty());

        // UDP between two other ports.
        let mut frame = message_frames(Direction::Sent, 0, 0, &[1u8; 10], 100).remove(0);
        let ports = ETHERNET_HEADER_LEN + 20;
        frame[ports..ports + 4].copy_from_slice(&[0x12, 0x34, 0x56, 0x78]);
        assert!(conditioner.push(&frame).is_empty());

        // A control payload too short to read a code from.
        assert!(
            conditioner
                .push(&udp_frame(Direction::Sent, &[0xFF, 0x00]))
                .is_empty()
        );
    }
}
