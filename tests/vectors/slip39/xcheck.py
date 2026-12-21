# Cross-check of Keystead's SLIP-39 code against Trezor's reference
# (python-shamir-mnemonic 0.3.0), in both directions. See ADR 0024.
#
#   python -m venv venv && venv/bin/pip install shamir-mnemonic==0.3.0
#   KSTD_SLIP39_XCHECK=<dir> cargo test -p keystead-wallet-core --lib slip39::tests::cross_check_write -- --ignored
#   venv/bin/python -I xcheck.py <dir>
#   KSTD_SLIP39_XCHECK=<dir> cargo test -p keystead-wallet-core --lib slip39::tests::cross_check_read -- --ignored
import json, sys
from shamir_mnemonic import combine_mnemonics, generate_mnemonics

folder = sys.argv[1]
with open(folder + "/ours.json", encoding="utf-8") as f:
    ours = json.load(f)

def chosen(group_threshold, groups, mnemonics):
    out = []
    for (threshold, _count), members in list(zip(groups, mnemonics))[:group_threshold]:
        out += members[:threshold]
    return out

theirs = []
for case in ours:
    pick = chosen(case["group_threshold"], case["groups"], case["mnemonics"])
    secret = combine_mnemonics(pick, case["passphrase"].encode())
    assert secret.hex() == case["secret"], ("ours -> reference mismatch", case["secret"])
    made = generate_mnemonics(
        case["group_threshold"],
        [tuple(g) for g in case["groups"]],
        bytes.fromhex(case["secret"]),
        case["passphrase"].encode(),
        case["extendable"],
        case["iteration_exponent"],
    )
    theirs.append({
        "secret": case["secret"],
        "passphrase": case["passphrase"],
        "chosen": chosen(case["group_threshold"], case["groups"], made),
    })
print("reference combined all", len(ours), "of our cases")
with open(folder + "/theirs.json", "w", encoding="utf-8") as f:
    json.dump(theirs, f)