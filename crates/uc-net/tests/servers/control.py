#!/usr/bin/env python3
"""Breaks the test servers on demand: a line `SERVER WHAT` on 127.0.0.1:2900.

The tests may run on another machine, such as Windows in a virtual one, which
cannot touch the containers itself. Only the words below are understood.
"""
import re, socketserver, subprocess

def sh(name, script):
    r = subprocess.run(['docker', 'exec', f'uc-{name}', 'sh', '-c', script], capture_output=True, text=True)
    return 'ok' if r.returncode == 0 else 'failed: ' + r.stderr.strip().replace('\n', ' ')

CLEAR = 'nft delete table inet uc 2>/dev/null; tc qdisc del dev eth0 root 2>/dev/null; true'
def rules(rule, out=None):
    # All at once, and before `tc` goes: in between, the rest of a file would
    # slip through.
    table = f'table inet uc {{ chain in {{ type filter hook input priority 0; {rule}; }}; '
    table += f'chain out {{ type filter hook output priority 0; {out}; }}; }}' if out else '}'
    return f"set -e; echo 'table inet uc; delete table inet uc; {table}' | nft -f -; tc qdisc del dev eth0 root 2>/dev/null || true"
# Both sides learn about it.
CUT = 'meta l4proto tcp ct state established reject with tcp reset'
KILL = "for p in $(ps -eo pid,ppid,args | awk '$2>1 && /ftpd|sshd|dropbear|smbd/ {print $1}'); do kill -9 $p 2>/dev/null; done; true"
WORDS = {
    'ok': CLEAR,
    # The cable is out: nothing arrives, nobody says anything.
    'silent': rules('drop'),
    # A firewall that knows only port 21; the ports for data are closed or dead.
    'no-data-reject': rules('tcp dport 21100-21179 reject with tcp reset'),
    'no-data-drop': rules('tcp dport 21100-21179 drop'),
    # Only the transfer that is under way hangs.
    # In both directions; `tc` alone would not hold up what comes in.
    'slow': rules('limit rate over 1 mbytes/second burst 100 kbytes drop') + '; tc qdisc add dev eth0 root tbf rate 8mbit burst 32k latency 400ms',
    'bad-line': CLEAR + '; tc qdisc add dev eth0 root netem delay 40ms 20ms loss 2%',
    # What is connected gets cut off, new connections are welcome.
    'cut': rules(CUT, CUT) + '; set +e; sleep 0.5; ' + CLEAR,
    # Sessions die, the server lives on.
    'kill': KILL,
    # What only somebody on the server itself can make.
    'links': 'cd /home/joe && rm -rf odd && mkdir odd && cd odd && mkdir dir && echo x > dir/inside && echo file > file '
             '&& ln -s dir todir && ln -s file tofile && ln -s nowhere broken && ln -s /etc abs '
             '&& truncate -s 5G big && touch -d 2001-02-03T04:05:06 old && mkdir locked && echo x > locked/x && chmod 0 locked '
             '&& chown -R -h joe:joe . ',
    # Nobody else has these in memory.
    **{f'numbers-{w}': f'seq 1 1500000 | head -c 9000000 > /home/joe/numbers-{w}; chown joe:joe /home/joe/numbers-{w}'
       for w in ('silent', 'pause', 'kill')},
    # Of Nextcloud. Its example files take most of it.
    'quota': 'cd /var/www/html && su -s /bin/sh www-data -c "php occ user:setting joe files quota 80MB"',
    'no-quota': 'cd /var/www/html && su -s /bin/sh www-data -c "php occ user:setting joe files quota none"',
    # Directories where Nextcloud keeps the parts of files.
    'parts': 'cd /var/www/html/data/joe && mkdir -p uploads && ls uploads',
    'fill': 'head -c 4900000 /dev/zero > /home/joe/full/filler; true',
}

class Handler(socketserver.StreamRequestHandler):
    def handle(self):
        m = re.fullmatch(r'([a-z]+) ([a-z-]+)', self.rfile.readline(100).decode('ascii', 'replace').strip())
        if m and m[2] == 'parts':
            r = subprocess.run(['docker', 'exec', f'uc-{m[1]}', 'sh', '-c', WORDS['parts']], capture_output=True, text=True)
            answer = ' '.join(['parts:', *r.stdout.split()]) if r.returncode == 0 else 'failed: ' + r.stderr.strip().replace('\n', ' ')
        elif m and m[2] in WORDS:
            answer = sh(m[1], WORDS[m[2]])
        elif m and m[2] in ('stop', 'start', 'pause', 'unpause', 'restart'):
            r = subprocess.run(['docker', m[2], *(['-t', '1'] if m[2] in ('stop', 'restart') else []), f'uc-{m[1]}'], capture_output=True)
            answer = 'ok' if r.returncode == 0 else 'failed: ' + r.stderr.decode().strip()
        else:
            answer = 'what?'
        self.wfile.write((answer + '\n').encode())

if __name__ == '__main__':
    socketserver.ThreadingTCPServer.allow_reuse_address = True
    socketserver.ThreadingTCPServer(('127.0.0.1', 2900), Handler).serve_forever()
