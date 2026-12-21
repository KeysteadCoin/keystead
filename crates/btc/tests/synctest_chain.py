#!/usr/bin/env python3
"""Gate 6.3 B-2 sync tests: builds a throwaway regtest chain in its own data
dir (~/nodes/btc-synctest) for crates/btc/tests/cut_off_sync.rs.

  phase A: 150 small blocks, each paying the test wallet 10,000 sat
  phase B:  40 blocks of about 1.6 MB (16 transactions of about 95 kB of
            OP_RETURN data each), each also paying the test wallet 10,000 sat

Usage (inside WSL): python3 synctest_chain.py ADDRS_FILE
ADDRS_FILE is written by the `print_addresses` test. Regtest only; local
test credentials.
"""
import base64, json, os, subprocess, sys, time, urllib.request, urllib.error

HOME = os.path.expanduser("~")
DATADIR = f"{HOME}/nodes/btc-synctest"
BITCOIND = f"{HOME}/nodes/bitcoin-29.1/bin/bitcoind"
URL = "http://127.0.0.1:18443/"
AUTH = base64.b64encode(b"kstd:regtest").decode()
PAY_SAT = 10_000
SMALL, BIG, BIG_TXS, DATA_BYTES = 150, 40, 16, 95_000


def rpc(method, *params, wallet=None):
    url = URL + (f"wallet/{wallet}" if wallet else "")
    body = json.dumps({"jsonrpc": "1.0", "id": 1, "method": method, "params": list(params)})
    req = urllib.request.Request(url, body.encode(), {"Authorization": f"Basic {AUTH}",
                                                      "Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=600) as r:
            out = json.load(r)
    except urllib.error.HTTPError as e:
        out = json.load(e)
    if out.get("error"):
        raise RuntimeError(f"{method}: {out['error']}")
    return out["result"]


def main():
    addrs = [a.strip() for a in open(sys.argv[1]) if a.strip()]
    assert addrs, "run the print_addresses test first"
    subprocess.run(["pkill", "-f", "bitcoind -regtest"], check=False)
    time.sleep(3)
    subprocess.run(["rm", "-rf", DATADIR], check=True)  # its own throwaway dir only
    os.makedirs(DATADIR)
    subprocess.run([BITCOIND, "-regtest", f"-datadir={DATADIR}", "-daemon", "-server",
                    "-blockfilterindex=1", "-peerblockfilters=1", "-listen=1",
                    "-bind=0.0.0.0:18444", "-rpcbind=0.0.0.0:18443", "-rpcallowip=0.0.0.0/0",
                    "-rpcuser=kstd", "-rpcpassword=regtest", "-fallbackfee=0.0002",
                    "-datacarriersize=100000", "-maxmempool=1000"], check=True)
    for _ in range(60):
        try:
            rpc("getblockcount")
            break
        except Exception:
            time.sleep(1)
    rpc("createwallet", "miner")
    miner = rpc("getnewaddress", wallet="miner")
    rpc("generatetoaddress", 120, miner)
    # Separate coins for the big transactions (no long unconfirmed chains).
    need = BIG * BIG_TXS
    for start in range(0, need, 200):
        outs = {rpc("getnewaddress", wallet="miner"): 0.05 for _ in range(min(200, need - start))}
        rpc("sendmany", "", outs, wallet="miner")
        rpc("generatetoaddress", 1, miner)
    base = rpc("getblockcount")
    for i in range(SMALL):
        rpc("sendtoaddress", addrs[i % len(addrs)], PAY_SAT / 1e8, wallet="miner")
        rpc("generatetoaddress", 1, miner)
    data = os.urandom(DATA_BYTES).hex()
    for i in range(BIG):
        for _ in range(BIG_TXS):
            raw = rpc("createrawtransaction", [], [{"data": data}])
            funded = rpc("fundrawtransaction", raw, {"fee_rate": 1}, wallet="miner")["hex"]
            signed = rpc("signrawtransactionwithwallet", funded, wallet="miner")["hex"]
            rpc("sendrawtransaction", signed)
        rpc("sendtoaddress", addrs[(SMALL + i) % len(addrs)], PAY_SAT / 1e8, wallet="miner")
        h = rpc("generatetoaddress", 1, miner)[0]
        if i == 0:
            print(f"first big block: {rpc('getblock', h, 1)['size']} bytes", flush=True)
    tip = rpc("getblockcount")
    print(f"tip {tip}; wallet paid in blocks {base + 1}..{tip}; "
          f"expected balance {(SMALL + BIG) * PAY_SAT} sat")


main()
