FROM debian:bookworm-slim
RUN apt-get update -qq && apt-get install -y -qq iptables iproute2 ca-certificates > /dev/null \
    && update-alternatives --set iptables /usr/sbin/iptables-legacy
COPY .state/certs/ca.pem /usr/local/share/ca-certificates/net-lab.crt
RUN update-ca-certificates > /dev/null
