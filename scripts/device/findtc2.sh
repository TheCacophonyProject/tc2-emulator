#!/bin/bash
# prints "ip hostname" for hosts on the LAN where the device key logs in as pi
for i in $(seq 1 254); do
  ( nc -z -G 1 192.168.1.$i 22 2>/dev/null && /tmp/devssh.sh 192.168.1.$i 'echo $(hostname)' 2>/dev/null | sed "s/^/192.168.1.$i /" ) &
done; wait
