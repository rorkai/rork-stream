# Not yet supported

- **Server-reflexive candidates.** A `stun:` server is accepted and not used, because a sender
  that answers checks learns the client's public address from them anyway.
- **IPv6 relayed addresses.** A relay allocates an IPv4 address, which reaches senders with IPv4
  candidates only.
- **Audio playback.** Audio packets are received and dropped.
