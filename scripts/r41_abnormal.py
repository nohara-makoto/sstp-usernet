#!/usr/bin/env python3
"""R41 abnormal termination test harness."""
import argparse, os, subprocess, sys, time, json, socket, shutil, tempfile

def free_port():
    s = socket.socket(); s.bind(('127.0.0.1', 0)); p = s.getsockname()[1]; s.close(); return p

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("kill_target", choices=["server", "client", "both"])
    ap.add_argument("--size", type=int, default=67108864)
    ap.add_argument("--pause", type=int, default=0)
    ap.add_argument("--kill-delay", type=float, default=2.0)
    ap.add_argument("--bin", default="/home/makoto/wstp-work/builds/target/release/wstp-r40-9")
    ap.add_argument("--out", default="/tmp/scratchpad/r41_abn_result")
    args = ap.parse_args()
    BIN = args.bin
    os.makedirs("/tmp/scratchpad", exist_ok=True)
    D = tempfile.mkdtemp(prefix="r41abn_", dir="/tmp/scratchpad")
    os.chdir(D)
    # Setup
    subprocess.run([BIN, "genkey", "--out", "srv"], capture_output=True)
    subprocess.run([BIN, "genkey", "--out", "cli"], capture_output=True)
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-keyout", "ca.key", "-out", "ca.crt", "-days", "2", "-nodes", "-subj", "/CN=T"], capture_output=True)
    subprocess.run(["openssl", "req", "-newkey", "rsa:2048", "-keyout", "srv.key", "-out", "srv.csr", "-nodes", "-subj", "/CN=srv"], capture_output=True)
    with open("/tmp/scratchpad/san.cnf", "w") as f:
        f.write("subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n")
    subprocess.run(["openssl", "x509", "-req", "-in", "srv.csr", "-CA", "ca.crt", "-CAkey", "ca.key", "-CAcreateserial", "-out", "srv.crt", "-days", "2", "-extfile", "/tmp/scratchpad/san.cnf"], capture_output=True)
    subprocess.run("cat srv.crt srv.key > fullchain.pem; mv srv.key privkey.pem", shell=True, capture_output=True)
    srv_port = 28443; front_port = 28080; target_port = 29991
    # Start server
    srv = subprocess.Popen([BIN, "serve", "--mode", "relay-yamux", "--listen", f"127.0.0.1:{srv_port}", "--transport", "ws", "--key", "srv", "--peer-spki", "cli.spki.der", "--allow-cidr", "127.0.0.1/32", "--queue-capacity", "4096"], stdout=open(f"{D}/srv.log","w"), stderr=subprocess.STDOUT)
    front = subprocess.Popen([BIN, "socks5", "--listen", f"127.0.0.1:{front_port}", "--url", f"ws://127.0.0.1:{srv_port}/", "--transport", "ws", "--key", "cli", "--peer-spki", "srv.spki.der", "--yamux", "--queue-capacity", "4096"], stdout=open(f"{D}/front.log","w"), stderr=subprocess.STDOUT)
    time.sleep(2)
    # Wait for ready
    for _ in range(50):
        try:
            s = socket.socket(); s.settimeout(0.5); s.connect(("127.0.0.1", front_port)); s.close(); break
        except: time.sleep(0.1)
    # Start target
    target = subprocess.Popen(["python3", "/home/makoto/wstp-work/repo-r41/wstp/tests/fixtures/target_pause.py", "--listen", f"127.0.0.1:{target_port}", "--pause", str(args.pause)], stdout=open(f"{D}/target.log","w"), stderr=subprocess.STDOUT)
    time.sleep(1)
    for _ in range(50):
        try:
            s = socket.socket(); s.settimeout(0.5); s.connect(("127.0.0.1", target_port)); s.close(); break
        except: time.sleep(0.1)
    # Start client transfer
    timing_file = f"{D}/timing.json"
    client = subprocess.Popen(["python3", "/home/makoto/wstp-work/repo-r41/wstp/tests/fixtures/fd_async3.py", str(front_port), str(target_port), str(args.size), "full", "120", "/home/makoto/wstp-work/payloads", timing_file, "--direct"], stdout=open(f"{D}/client.log","w"), stderr=subprocess.STDOUT)
    # Wait for transfer to start
    time.sleep(args.kill_delay)
    # Kill
    if args.kill_target in ("server", "both"):
        srv.terminate()
    if args.kill_target in ("client", "both"):
        client.terminate()
    # Wait
    time.sleep(5)
    # Collect
    for p in [client, srv, front, target]:
        try: p.terminate(); p.wait(timeout=5)
        except: p.kill()
    print(f"=== ABNORMAL TEST RESULT ===")
    print(f"KILL_TARGET={args.kill_target} SIZE={args.size}")
    print(f"=== client.log (tail) ===")
    print(open(f"{D}/client.log").read()[-500:])
    print(f"=== srv.log (tail) ===")
    print(open(f"{D}/srv.log").read()[-300:])
    print(f"=== front.log (tail) ===")
    print(open(f"{D}/front.log").read()[-300:])
    print(f"=== target.log (tail) ===")
    print(open(f"{D}/target.log").read()[-300:])
    for name, proc in [("srv", srv), ("front", front)]:
        try:
            fd_count = len(os.listdir(f"/proc/{proc.pid}/fd"))
            print(f"FD_COUNT_{name}={fd_count}")
        except: print(f"FD_COUNT_{name}=N/A (process exited)")
    print(f"RESULT_DIR={D}")
    result = {"kill_target": args.kill_target, "size": args.size, "result_dir": D}
    if os.path.exists(timing_file):
        result["timing"] = open(timing_file).read()[-500:]
    json.dump(result, open(args.out + ".json", "w"), indent=2)
    print(f"Saved to {args.out}.json")

if __name__ == "__main__":
    main()
