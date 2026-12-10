# Not yet supported

- **Server-reflexive candidates.** A `stun:` server is accepted and not used, because a sender
  that answers checks learns the client's public address from them anyway.
- **IPv6 relayed addresses.** A relay allocates an IPv4 address, which reaches senders with IPv4
  candidates only.
- **Audio playback.** Audio packets are received and dropped.
- **H.265 pictures that go on after a fragmented NAL unit.** str0m 0.26 ends an H.265 access
  unit where a fragmented NAL unit ends rather than at the RTP marker, so a picture with any NAL
  unit after a fragmented one, such as a second slice or a suffix SEI, arrives in parts. A
  libwebrtc sender that encodes with VideoToolbox ends each picture with its only slice, and 0 of
  about 1,400 of its frames arrived split (2026-12-09). That is why H.265 is offered only when the caller asks for it.
- **H.265 aggregation with PACI.** str0m 0.26 drops the NAL unit header of a PACI packet's
  payload (RFC 7798 section 4.4.4), so such a picture does not decode. libwebrtc does not send
  PACI.
- **H.264 parameter sets apart from the IDR picture.** After a gap or a new RTP stream the
  session drops every access unit before the next key frame, and it keeps the H.265 parameter
  sets among them but not the H.264 ones. An H.264 sender has to put its SPS and PPS in the IDR
  picture's access unit, as libwebrtc does (2026-12-09).
- **Parameter sets in the answer.** The decoder reads the parameter sets from the stream, so a
  sender that gives them only in `sprop-parameter-sets`, or `sprop-vps`, `sprop-sps` and
  `sprop-pps`, shows no picture. libwebrtc sends them before every key frame.
