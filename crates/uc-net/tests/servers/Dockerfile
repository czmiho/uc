# Real servers for `tests/live.rs`; see README.md. One target for each.
FROM debian:stable-slim AS base
RUN apt-get update && apt-get install -y --no-install-recommends \
      iproute2 nftables openssl procps python3-minimal && \
    useradd -m -s /bin/bash joe && echo 'joe:heslo' | chpasswd && \
    openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj /CN=uc-test \
      -keyout /etc/ssl/uc.key -out /etc/ssl/uc.crt && \
    cat /etc/ssl/uc.key /etc/ssl/uc.crt > /etc/ssl/uc.pem && chmod 600 /etc/ssl/uc.pem /etc/ssl/uc.key
COPY start.sh /start.sh
ENTRYPOINT ["/bin/sh", "/start.sh"]

FROM base AS vsftpd
RUN apt-get install -y --no-install-recommends vsftpd
CMD ["vsftpd"]

FROM base AS proftpd
RUN apt-get install -y --no-install-recommends proftpd-core proftpd-mod-crypto
CMD ["proftpd"]

FROM base AS pureftpd
RUN apt-get install -y --no-install-recommends pure-ftpd
CMD ["pureftpd"]

FROM base AS sshd
RUN apt-get install -y --no-install-recommends openssh-server openssh-client
CMD ["sshd"]

FROM base AS dropbear
RUN apt-get install -y --no-install-recommends dropbear-bin openssh-client && mkdir -p /etc/dropbear
CMD ["dropbear"]

FROM base AS samba
RUN apt-get install -y --no-install-recommends samba
CMD ["samba"]

# --- object storage and WebDAV

FROM base AS seaweedfs
COPY --from=chrislusf/seaweedfs:latest /usr/bin/weed /usr/bin/weed
CMD ["seaweedfs"]

FROM base AS garage
COPY --from=dxflrs/garage:v2.1.0 /garage /usr/bin/garage
CMD ["garage"]

FROM base AS apache
RUN apt-get install -y --no-install-recommends apache2 apache2-utils
CMD ["apache"]

FROM nextcloud:stable-apache AS nextcloud
RUN apt-get update && apt-get install -y --no-install-recommends iproute2 nftables procps
COPY start.sh /start.sh
ENTRYPOINT ["/bin/sh", "/start.sh"]
CMD ["nextcloud"]
