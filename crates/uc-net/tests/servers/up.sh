#!/bin/bash
# up.sh [down]: start or remove the servers. Everything listens on 127.0.0.1 only.
cd "$(dirname "$0")" || exit 1
all="vsftpd implicit proftpd pureftpd sshd dropbear samba seaweedfs garage apache nextcloud"
for n in $all; do docker rm -fv uc-$n >/dev/null 2>&1; done
[ "$1" = down ] && { docker network rm uc-net >/dev/null 2>&1; exit; }
docker network create uc-net >/dev/null 2>&1
one() { # name target ports command...
  local n=$1 t=$2 p=$3 o=(); shift 3
  for x in $p; do o+=(-p "127.0.0.1:$x"); done
  docker run -d --name "uc-$n" --hostname "uc-$n" --network uc-net --cap-add NET_ADMIN --cap-add SYS_NICE --cap-add DAC_READ_SEARCH --init \
    --tmpfs /home/joe:size=1500m,mode=755 --tmpfs /home/joe/full:size=5m "${o[@]}" "uc-test-$t" "$@" >/dev/null
}
docker build -q --target base . >/dev/null || exit 1
for t in vsftpd proftpd pureftpd sshd dropbear samba seaweedfs garage apache nextcloud; do
  docker build -q --target $t -t uc-test-$t . >/dev/null || echo "$t failed" &
done; wait
one vsftpd   vsftpd   "2121:21 21100-21119:21100-21119" vsftpd 21100-21119
one implicit vsftpd   "2990:990 21120-21139:21120-21139" vsftpd-implicit 21120-21139
one proftpd  proftpd  "2122:21 21140-21159:21140-21159" proftpd 21140-21159
one pureftpd pureftpd "2123:21 21160-21179:21160-21179" pureftpd 21160-21179
one sshd     sshd     "2022:22 2023:2023" sshd
one dropbear dropbear "2024:22" dropbear
one samba    samba    "445:445" samba
one seaweedfs seaweedfs "2833:8333" seaweedfs
one garage   garage   "2390:3900" garage
one apache   apache   "2080:80 2443:443" apache
one nextcloud nextcloud "2081:80" nextcloud
for n in seaweedfs garage apache nextcloud; do
  for i in $(seq 120); do docker exec uc-$n test -e /ready && break; sleep 1; done
done
docker ps --filter name=uc- --format '{{.Names}} {{.Status}}'
