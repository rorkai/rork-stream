FROM debian:bookworm-slim
RUN apt-get update -qq && apt-get install -y -qq tayga iptables iproute2 > /dev/null \
    && update-alternatives --set iptables /usr/sbin/iptables-legacy
COPY tayga.conf /etc/tayga.conf
# Routes the NAT64 prefix into tayga and masquerades its IPv4 pool onto the IPv4 networks, as in
# tayga's README.
CMD tayga --mktun \
    && ip link set nat64 up \
    && ip addr add 172.30.2.64 dev nat64 \
    && ip addr add fd00:64::64 dev nat64 \
    && ip route add 192.168.255.0/24 dev nat64 \
    && ip -6 route add fd00:6464::/96 dev nat64 \
    && iptables -t nat -A POSTROUTING -s 192.168.255.0/24 -j MASQUERADE \
    && exec tayga -d
