"""The red-team lane (`scripts/security.sh redteam`): one round of attack probes on
every attacker surface of a live orrery, each candidate verified by three reruns.

`python -m security.redteam --round N --seed S --out DIR [--surface NAME ...]`
needs the lane's stores up and orrery built (the script does both).
"""
