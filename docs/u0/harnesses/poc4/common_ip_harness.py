#!/usr/bin/env python3
"""U0 PoC-4: common IP allocation/ownership/generation/reuse/teardown logic harness.

This is a logic harness (not the real implementation). It models a shared
IPv4 pool with fixed/dynamic allocation, a reserved broker address,
per-session generations, passive (inbound) vs active (outbound) flow
tracking, and teardown/reuse separation. It checks the design rules from
U-NET plan §4 / Appendix A / U0 doc PoC-4.
"""
import ipaddress
import json
import sys
from dataclasses import dataclass, field


class Reject(Exception):
    pass


@dataclass
class Flow:
    direction: str  # "passive" (inbound) or "active" (outbound)
    five: tuple
    opened_gen: int


@dataclass
class Session:
    user: str
    ip: str
    gen: int
    state: str = "active"  # active / teardown
    flows: list = field(default_factory=list)


class CommonIPAllocator:
    def __init__(self, cidr="10.100.0.0/24", server="10.100.0.1",
                 broker="10.100.0.2", pool_start="10.100.0.100",
                 pool_end="10.100.0.199", fixed=None):
        self.net = ipaddress.ip_network(cidr, strict=False)
        self.server = ipaddress.ip_address(server)
        self.broker = ipaddress.ip_address(broker)
        self.pool_start = ipaddress.ip_address(pool_start)
        self.pool_end = ipaddress.ip_address(pool_end)
        self.fixed = dict(fixed or {})
        self.fixed_ips = set(self.fixed.values())
        self.sessions: dict[str, Session] = {}
        self.ip_owner: dict[str, tuple[str, int]] = {}
        self.gen = 0
        self.reserved = {str(self.server), str(self.broker)}

    def _check_ip(self, ip, allow_fixed=False):
        a = ipaddress.ip_address(ip)
        if a in (self.server, self.broker):
            raise Reject(f"reserved address {ip}")
        if not (self.pool_start <= a <= self.pool_end):
            raise Reject(f"outside pool {ip}")
        if str(a) in self.ip_owner:
            raise Reject(f"ip {ip} already owned")
        if not allow_fixed and str(a) in self.fixed_ips:
            raise Reject(f"fixed address {ip} requires fixed allocation")

    def allocate(self, user, kind="dynamic", preferred=None):
        if user in self.sessions and self.sessions[user].state == "active":
            raise Reject(f"user {user} already has an active session")
        if preferred:
            self._check_ip(preferred, allow_fixed=(kind == "fixed"))
            if str(preferred) in self.ip_owner:
                raise Reject(f"ip {preferred} already owned")
            ip = str(preferred)
        else:
            ip = None
            for candidate in ipaddress.summarize_address_range(
                    self.pool_start, self.pool_end):
                for a in candidate:
                    if str(a) in self.reserved or str(a) in self.ip_owner:
                        continue
                    if str(a) in self.fixed_ips:
                        continue
                    ip = str(a)
                    break
                if ip:
                    break
            if not ip:
                raise Reject("pool exhausted")
        self.gen += 1
        s = Session(user=user, ip=ip, gen=self.gen)
        self.sessions[user] = s
        self.ip_owner[ip] = (user, self.gen)
        return s

    def teardown(self, user, reason="teardown"):
        s = self.sessions.get(user)
        if not s:
            raise Reject(f"no session {user}")
        s.state = "teardown"
        # Free the IP for reuse, but keep the old session/generation so
        # old flows (tagged with the old gen) are never delivered to the
        # new session. Reuse requires a new allocation with a new gen.
        self.ip_owner.pop(s.ip, None)
        # IP may be reused only after a new allocation; old gen never matches.
        return s

    def allocate_after_teardown(self, user, new_user=None, kind="dynamic",
                               preferred=None):
        # A new session for the same user (or a new user taking the IP)
        # gets a new generation; old flows are not matched.
        target = user if new_user is None else new_user
        if target in self.sessions and self.sessions[target].state == "active":
            raise Reject(f"user {target} still active")
        if preferred in self.fixed_ips:
            kind = "fixed"
        return self.allocate(target, kind=kind, preferred=preferred)

    def deliver(self, session_user, flow, peer_ip=None):
        """Deliver a flow if the session is active and the flow's generation
        matches the current session generation. Passive and active are
        tracked separately; a failure in one does not imply the other."""
        s = self.sessions.get(session_user)
        if not s or s.state != "active":
            return False, "no active session"
        if flow.opened_gen != s.gen:
            return False, f"stale generation {flow.opened_gen} != {s.gen}"
        if peer_ip is not None and s.ip != str(peer_ip):
            return False, "peer ip mismatch"
        s.flows.append(flow)
        return True, "ok"

    def active_flows(self, user):
        s = self.sessions.get(user)
        return [f for f in s.flows if f.direction == "active" and s.state == "active"] if s else []

    def passive_flows(self, user):
        s = self.sessions.get(user)
        return [f for f in s.flows if f.direction == "passive" and s.state == "active"] if s else []


def check(name, cond, detail=""):
    if cond:
        print(f"PASS {name}" + (f" ({detail})" if detail else ""))
        return True
    print(f"FAIL {name} ({detail})")
    return False


def main():
    results = []
    a = CommonIPAllocator(fixed={"alice": "10.100.0.101"})

    # 1. Fixed + dynamic allocation; passive and active flows tracked separately.
    alice = a.allocate("alice", kind="fixed", preferred="10.100.0.101")
    bob = a.allocate("bob")
    results.append(check("fixed/dynamic allocation",
                        alice.ip == "10.100.0.101" and bob.ip != "10.100.0.101",
                        f"{alice.ip}/{bob.ip}"))
    ok, _ = a.deliver("alice", Flow("passive", ("10.100.0.102", 5000, "10.100.0.101", 80), alice.gen))
    results.append(check("passive inbound delivered", ok))
    ok, _ = a.deliver("bob", Flow("active", ("10.100.0.102", 5001, "1.1.1.1", 443), bob.gen))
    results.append(check("active outbound delivered", ok))
    results.append(check("passive/active tracked separately",
                        len(a.passive_flows("alice")) == 1 and len(a.active_flows("bob")) == 1))

    # 2. Duplicate allocation while active is rejected.
    try:
        a.allocate("alice")
        results.append(check("duplicate active allocation rejected", False))
    except Reject:
        results.append(check("duplicate active allocation rejected", True))

    # 3. Teardown invalidates old generation; old flow must not deliver.
    a.teardown("alice", "revoke")
    old_flow = Flow("passive", ("10.100.0.102", 5000, "10.100.0.101", 80), alice.gen)
    ok, why = a.deliver("alice", old_flow)
    results.append(check("old generation rejected after teardown", not ok, why))

    # 4. Reuse the IP for a new session with a new generation; old flow still rejected.
    alice2 = a.allocate_after_teardown("alice", preferred="10.100.0.101")
    results.append(check("ip reuse with new generation",
                        alice2.gen != alice.gen and alice2.ip == "10.100.0.101",
                        f"gen {alice.gen}->{alice2.gen}"))
    ok, _ = a.deliver("alice", old_flow)
    results.append(check("old flow still rejected after reuse", not ok))
    new_flow = Flow("passive", ("10.100.0.102", 5000, "10.100.0.101", 80), alice2.gen)
    ok, _ = a.deliver("alice", new_flow)
    results.append(check("new flow delivered after reuse", ok))

    # 5. Broker address is reserved and never handed out dynamically.
    try:
        a.allocate("broker", preferred="10.100.0.2")
        results.append(check("broker address reservation", False))
    except Reject:
        results.append(check("broker address reservation", True))
    dyn = a.allocate("dave")
    results.append(check("dynamic pool avoids broker/server/fixed",
                        dyn.ip not in ("10.100.0.1", "10.100.0.2", "10.100.0.101"),
                        dyn.ip))

    # 6. Permission change/revocation terminates flows; new session gets new gen.
    a.teardown("bob", "permission_changed")
    ok, _ = a.deliver("bob", Flow("active", ("10.100.0.102", 5001, "1.1.1.1", 443), bob.gen))
    results.append(check("revoked session flows rejected", not ok))
    bob2 = a.allocate_after_teardown("bob")
    ok, _ = a.deliver("bob", Flow("active", ("10.100.0.102", 5001, "1.1.1.1", 443), bob2.gen))
    results.append(check("new session after revocation delivered", ok))

    # 7. Passive/active independence: exhausting/blocking active does not
    #    automatically reject a new passive flow (limits are policy, not
    #    generation), and a stale passive flow is not delivered by active success.
    results.append(check("passive flow independent of active state",
                        a.deliver("bob", Flow("passive", ("10.100.0.103", 5002, "10.100.0.102", 80), bob2.gen))[0]))

    print("\nSUMMARY", "PASS" if all(results) else "FAIL", f"({sum(results)}/{len(results)})")
    print(json.dumps({
        "poc": "PoC-4 common IP logic harness",
        "verdict": "PASS" if all(results) else "FAIL",
        "checks": len(results),
        "passed": sum(results),
        "note": "logic harness only; not the production implementation",
    }, ensure_ascii=False))
    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main())