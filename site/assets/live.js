// Live data for keysteadcoin.com's Explorer, Mining pools and Network pages.
// Everything comes from the project's read-only public API (served by a
// Keystead node; contract in docs/design/public-api.md). Every value is put
// on the page as text (textContent), never as HTML, and every lookup is
// checked against the expected shape before it is requested.
(function () {
  "use strict";

  var API = "https://api.keysteadcoin.com/testnet/v1";
  var NETWORK = "Testnet";
  var REFRESH_MS = 30000;
  var BLOCKS_PAGE = 15;
  var ADDRESS_PAGE = 25;
  var LANES = {
    sha256d: "SHA-256 (merged with Bitcoin)",
    scrypt: "Scrypt (merged with Litecoin and Dogecoin)",
    randomx: "RandomX (CPU, merged with Monero)",
    kawpow: "KawPow (GPU)",
  };

  function $(id) { return document.getElementById(id); }

  function el(tag, text, cls) {
    var e = document.createElement(tag);
    if (text !== undefined && text !== null) e.textContent = String(text);
    if (cls) e.className = cls;
    return e;
  }

  function get(path) {
    return getAt(API, path);
  }

  // As get(), from another network's API (the Network page's switch).
  function getAt(base, path) {
    var ctrl = new AbortController();
    var timer = setTimeout(function () { ctrl.abort(); }, 10000);
    return fetch(base + path, { signal: ctrl.signal, headers: { Accept: "application/json" } })
      .then(function (r) {
        clearTimeout(timer);
        // 404: nothing there; 400: not a valid height, hash or address (a typo).
        if (r.status === 404 || r.status === 400) return null;
        if (!r.ok) throw new Error("HTTP " + r.status);
        return r.json();
      }, function (e) { clearTimeout(timer); throw e; });
  }

  // "1234567" H/s -> "1.23 MH/s". Rates arrive as decimal strings (they can pass
  // what a JavaScript number holds exactly); a few digits are enough to show.
  function hashrate(hps) {
    var n = Number(hps);
    if (!isFinite(n) || n < 0) return "–";
    var units = ["H/s", "kH/s", "MH/s", "GH/s", "TH/s", "PH/s", "EH/s"];
    var i = 0;
    while (n >= 1000 && i < units.length - 1) { n /= 1000; i++; }
    return (n >= 100 ? n.toFixed(0) : n >= 10 ? n.toFixed(1) : n.toFixed(2)) + " " + units[i];
  }

  function num(n) {
    var v = Number(n);
    return n !== null && n !== undefined && isFinite(v) ? v.toLocaleString("en-US") : "–";
  }

  // Amounts arrive as exact decimal strings ("1234.5"); only grouped here.
  function amount(s) {
    if (typeof s !== "string" || !/^\d+(\.\d+)?$/.test(s)) return "–";
    var parts = s.split(".");
    return parts[0].replace(/\B(?=(\d{3})+(?!\d))/g, ",") + (parts[1] ? "." + parts[1] : "") + " KSTD";
  }

  // An exact whole number sent as a decimal string (a difficulty can pass
  // what a JavaScript number holds exactly), grouped without converting it.
  function grouped(s) {
    return typeof s === "string" && /^\d+$/.test(s) ? s.replace(/\B(?=(\d{3})+(?!\d))/g, ",") : "–";
  }

  // A change to an address's coins: "-1.5" spent, "1.5" received.
  function signedAmount(s) {
    if (typeof s !== "string") return "–";
    return s.charAt(0) === "-" ? "−" + amount(s.slice(1)) : "+" + amount(s);
  }

  function pct(bp) {
    var v = Number(bp);
    return isFinite(v) ? (v / 100).toFixed(v % 100 === 0 ? 0 : 1) + "%" : "–";
  }

  function ago(unix) {
    var s = Math.max(0, Math.round(Date.now() / 1000 - Number(unix)));
    if (!isFinite(s)) return "–";
    if (s < 60) return s + " s ago";
    if (s < 3600) return Math.round(s / 60) + " min ago";
    if (s < 86400) return Math.round(s / 3600) + " h ago";
    return Math.round(s / 86400) + " days ago";
  }

  function when(unix) {
    return typeof unix === "number" ? new Date(unix * 1000).toUTCString() + " (" + ago(unix) + ")" : "–";
  }

  function short(hash) {
    return typeof hash === "string" && hash.length > 20 ? hash.slice(0, 10) + "…" + hash.slice(-8) : String(hash);
  }

  function status(id, text, warn) {
    var s = $(id);
    if (!s) return;
    s.textContent = text;
    s.className = warn ? "live-status live-warn" : "live-status";
  }

  // A tile; its hint may be text or a node (one holding a link).
  function tile(label, value, hint) {
    var t = el("div", null, "live-tile");
    t.appendChild(el("p", label, "live-label"));
    t.appendChild(el("p", value, "live-value"));
    if (hint instanceof Node) { var h = el("p", null, "live-hint"); h.appendChild(hint); t.appendChild(h); }
    else if (hint) t.appendChild(el("p", hint, "live-hint"));
    return t;
  }

  function table(head, rows) {
    var wrap = el("div", null, "live-scroll");
    var t = el("table", null, "live-table");
    var tr = el("tr");
    head.forEach(function (h) { tr.appendChild(el("th", h)); });
    var thead = el("thead"); thead.appendChild(tr); t.appendChild(thead);
    var tb = el("tbody");
    rows.forEach(function (r) { tb.appendChild(row(r)); });
    t.appendChild(tb); wrap.appendChild(t);
    return wrap;
  }

  function row(cells) {
    var tr = el("tr");
    cells.forEach(function (c) {
      var td = el("td");
      if (c instanceof Node) td.appendChild(c); else td.textContent = c;
      tr.appendChild(td);
    });
    return tr;
  }

  function laneRows(lanes) {
    return (Array.isArray(lanes) ? lanes : []).map(function (l) {
      return [LANES[l.algo] || String(l.algo), hashrate(l.hashrate_hps), grouped(l.difficulty), pct(l.share_bp)];
    });
  }

  function offline(id) {
    status(id, "Can't reach the Keystead " + NETWORK.toLowerCase() + " right now. If the public testnet hasn't started yet, this page fills in once it has.", true);
  }

  function button(text, onClick, disabled) {
    var b = el("button", text, "live-btn live-btn-quiet");
    b.type = "button";
    b.disabled = !!disabled;
    b.addEventListener("click", onClick);
    return b;
  }

  // ---------- Explorer ----------
  var QUERY = {
    height: /^\d{1,10}$/,
    hash: /^[0-9a-fA-F]{64}$/,
    address: /^t?kstd1[02-9ac-hj-np-z]{20,100}$/,
  };
  var VIEWS = ["block", "tx", "address", "q"];
  // The tip as last seen, for "Next block" and the blocks pager.
  var tipHeight = null;

  // Whether `value` is something the `view` takes: links are made only
  // from values that pass, whatever the API sent.
  function valid(view, value) {
    var v = String(value);
    if (view === "block") return QUERY.height.test(v) || QUERY.hash.test(v);
    if (view === "tx") return QUERY.hash.test(v);
    if (view === "address") return QUERY.address.test(v);
    return false;
  }

  // A link to one of the explorer's own views: followed in place, so the
  // back button walks the views. Plain text if the value doesn't check out.
  function link(text, view, value) {
    if (!valid(view, value)) return el("span", text, "mono");
    var a = el("a", text, "mono");
    a.href = "/explorer?" + view + "=" + encodeURIComponent(String(value));
    a.addEventListener("click", function (e) {
      if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
      e.preventDefault();
      go(view, String(value));
    });
    return a;
  }

  function go(view, value) {
    history.pushState(null, "", "/explorer?" + view + "=" + encodeURIComponent(value));
    show();
    var out = $("lookup");
    if (out && out.scrollIntoView) out.scrollIntoView({ block: "start", behavior: "smooth" });
  }

  function current() {
    var params = new URLSearchParams(location.search);
    for (var i = 0; i < VIEWS.length; i++) {
      var v = params.get(VIEWS[i]);
      if (v) return { view: VIEWS[i], value: v.trim() };
    }
    return null;
  }

  // Shows the view the address bar names. Only the latest lookup's answer
  // is shown, however the answers arrive.
  var showing = 0;
  function show() {
    var out = $("lookup");
    out.textContent = "";
    var turn = ++showing;
    var c = current();
    if (!c) return;
    if (c.view === "q") $("q").value = c.value;
    var shown = c.view === "q" ? resolve(c.value) : c.view === "block" ? showBlock(c.value)
      : c.view === "tx" ? showTx(c.value) : showAddress(c.value);
    if (!shown) return;
    out.appendChild(el("p", "Looking up…", "live-status"));
    shown.then(function (card) {
      if (turn !== showing) return;
      out.textContent = "";
      out.appendChild(card || notFound(c.value));
    }).catch(function () {
      if (turn !== showing) return;
      out.textContent = "";
      out.appendChild(el("p", "Couldn't look that up right now. Try again in a minute.", "live-status live-warn"));
    });
  }

  function notFound(q) {
    return el("p", "Nothing found on the " + NETWORK.toLowerCase() + " for " + q + ". Check it and try again: a block height, a block or transaction hash (64 characters), or a Keystead address.", "live-status live-warn");
  }

  // A search box entry: a height, a block hash or transaction ID, or an
  // address. A 64-character hash is tried as a block, then a transaction.
  function resolve(q) {
    if (QUERY.height.test(q)) return showBlock(q);
    if (QUERY.hash.test(q)) {
      return showBlock(q).then(function (card) { return card || showTx(q); });
    }
    if (QUERY.address.test(q)) return showAddress(q);
    $("lookup").appendChild(el("p", "Enter a block height, a block or transaction hash (64 characters), or a Keystead address.", "live-status live-warn"));
    return null;
  }

  function showBlock(id) {
    if (!QUERY.height.test(id) && !QUERY.hash.test(id)) return Promise.resolve(null);
    return get("/block/" + id.toLowerCase()).then(function (b) { return b && blockCard(b); });
  }

  function showTx(id) {
    if (!QUERY.hash.test(id)) return Promise.resolve(null);
    return get("/tx/" + id.toLowerCase()).then(function (t) { return t && txCard(t); });
  }

  function showAddress(id) {
    if (!QUERY.address.test(id)) return Promise.resolve(null);
    return get("/address/" + id + "?limit=" + ADDRESS_PAGE).then(function (a) { return a && addressCard(a); });
  }

  var ROLES = { payout: "Miner or stakers", dev_fund: "Dev fund (0.5%)", lp_fund: "Liquidity pool fund (0.5%)", launch_beacon: "Launch beacon: drand signature proving nothing was mined before launch" };
  var KINDS = { pay: "Payment", stake: "Stake", unbonding: "Unstaking", data: "Data", extension: "Extension" };

  function blockCard(b) {
    var card = el("div", null, "live-card");
    card.appendChild(el("h3", "Block " + num(b.height)));
    var nav = el("div", null, "live-pager");
    if (b.height > 0) nav.appendChild(link("← Block " + num(b.height - 1), "block", b.height - 1));
    if (b.confirmations > 1) nav.appendChild(link("Block " + num(b.height + 1) + " →", "block", b.height + 1));
    card.appendChild(nav);
    if (b.matched_commitment) {
      card.appendChild(el("p", "You entered this block's commitment, the hash mining pools show. The block's own hash, which names it everywhere else, is shown below.", "live-status"));
    }
    if (b.cancelled) {
      card.appendChild(el("p", "The next block's stakers rejected this block: its transactions were cancelled and did not happen. They went back to wait for another block.", "live-status live-warn"));
    }
    card.appendChild(table(["", ""], [
      ["Hash", el("span", b.hash, "mono break")],
      ["Previous block", b.height > 0 ? link(short(b.parent_hash), "block", b.parent_hash) : "None: this is the first block"],
      ["Time", when(b.time)],
      ["Mined with", LANES[b.algo] || String(b.algo || "–")],
      ["Difficulty", grouped(b.difficulty)],
      ["Size", num(b.size) + " bytes"],
      ["Confirmations", num(b.confirmations)],
      ["Final", b.final ? "Yes: covered by a finality checkpoint" : "Not yet"],
      ["Stakers' votes", b.votes === undefined ? "–" : num(b.votes) + " of 5"],
      ["Transactions", num(b.tx_count)],
      ["Paid out by this block", amount(b.reward)],
    ]));
    var paid = (Array.isArray(b.miner_outputs) ? b.miner_outputs : []).map(function (o) {
      return [o.address ? link(o.address, "address", o.address) : "–", amount(o.amount), ROLES[o.role] || "–"];
    });
    if (paid.length) {
      card.appendChild(el("h4", "Paid by this block"));
      card.appendChild(el("p", "New coins and fees, paid in the block's first transaction to the miner and, once voting runs, to stakers for their votes. Consensus requires 0.5% to the dev fund and 0.5% to the liquidity pool fund.", "live-hint"));
      card.appendChild(table(["Paid to", "Amount", "For"], paid));
    }
    var txs = Array.isArray(b.txs) ? b.txs : [];
    if (txs.length) {
      card.appendChild(el("h4", "Transactions"));
      card.appendChild(table(["Transaction", "Type", "Amount", "Fee"], txs.map(function (t) {
        return [link(short(t.txid), "tx", t.txid), t.kind === "coinbase" ? "New coins" : "Payment", amount(t.amount), t.fee === null ? "–" : amount(t.fee)];
      })));
      if (b.tx_count > txs.length) card.appendChild(el("p", "Showing the first " + num(txs.length) + " of " + num(b.tx_count) + ".", "live-hint"));
    }
    return card;
  }

  function txCard(t) {
    var card = el("div", null, "live-card");
    var mined = t.block_height !== null && t.block_height !== undefined;
    card.appendChild(el("h3", t.kind === "coinbase" ? "Transaction: new coins" : "Transaction"));
    card.appendChild(table(["", ""], [
      ["ID", el("span", t.txid, "mono break")],
      ["Status", mined ? link("In block " + num(t.block_height), "block", t.block_height) : "Waiting to be mined"],
      ["Time", mined ? when(t.time) : "–"],
      ["Confirmations", num(t.confirmations)],
      ["Final", t.final ? "Yes: covered by a finality checkpoint" : "Not yet"],
      ["Fee", amount(t.fee)],
      ["Size", t.size === null ? "–" : num(t.size) + " bytes"],
    ]));
    card.appendChild(el("h4", "From"));
    if (t.kind === "coinbase") {
      card.appendChild(el("p", "New coins and the block's fees: a block's first transaction spends nothing.", "live-hint"));
    } else if (!Array.isArray(t.inputs)) {
      card.appendChild(el("p", "Shown once the transaction is in a block.", "live-hint"));
    } else {
      card.appendChild(table(["Address", "Amount", "Coins spent"], t.inputs.map(function (i) {
        return [i.address ? link(i.address, "address", i.address) : "–", amount(i.amount), link(short(i.txid) + ":" + i.vout, "tx", i.txid)];
      })));
      if (t.input_count > t.inputs.length) card.appendChild(el("p", "Showing the first " + num(t.inputs.length) + " of " + num(t.input_count) + ".", "live-hint"));
    }
    var outs = (Array.isArray(t.outputs) ? t.outputs : []).map(function (o) {
      return [num(o.n), o.address ? link(o.address, "address", o.address) : "–", amount(o.amount), KINDS[o.kind] || "–"];
    });
    if (outs.length) {
      card.appendChild(el("h4", "Paid to"));
      card.appendChild(table(["#", "Address", "Amount", "Kind"], outs));
      if (t.output_count > outs.length) card.appendChild(el("p", "Showing the first " + num(outs.length) + " of " + num(t.output_count) + ".", "live-hint"));
    }
    return card;
  }

  function addressRows(txs) {
    return (Array.isArray(txs) ? txs : []).map(function (t) {
      return [link(short(t.txid), "tx", t.txid), link(num(t.height), "block", t.height), ago(t.time), signedAmount(t.amount)];
    });
  }

  function addressCard(a) {
    var card = el("div", null, "live-card");
    card.appendChild(el("h3", "Address"));
    card.appendChild(table(["", ""], [
      ["Address", el("span", a.address, "mono break")],
      ["Balance", amount(a.balance)],
      ["Received in total", amount(a.total_received)],
      ["Sent in total", amount(a.total_sent)],
      ["Transactions", num(a.tx_count)],
    ]));
    card.appendChild(el("p", "Mined transactions only; one waiting to be mined shows once it is in a block. Totals count change sent back to the same address on both sides.", "live-hint"));
    var list = table(["Transaction", "Block", "Time", "Amount"], addressRows(a.txs));
    card.appendChild(el("h4", "Transactions"));
    card.appendChild(list);
    var next = a.next;
    if (next) {
      var more = button("Show older", function () {
        more.disabled = true;
        get("/address/" + encodeURIComponent(a.address) + "?limit=" + ADDRESS_PAGE + "&before=" + encodeURIComponent(next)).then(function (page) {
          var body = list.querySelector("tbody");
          addressRows(page && page.txs).forEach(function (r) { body.appendChild(row(r)); });
          next = page && page.next;
          if (next) more.disabled = false; else more.remove();
        }).catch(function () { more.disabled = false; });
      });
      var pager = el("div", null, "live-pager"); pager.appendChild(more); card.appendChild(pager);
    }
    return card;
  }

  // The funds and emission panel: where the 1% goes, checkable on-chain.
  function funds(f) {
    var box = $("ex-funds");
    if (!box) return;
    box.textContent = "";
    if (!f) { box.appendChild(el("p", "Not available right now.", "live-status")); return; }
    function fund(label, x) {
      if (!x || typeof x.address !== "string") return tile(label, "–");
      var hint = el("span");
      hint.appendChild(link(short(x.address), "address", x.address));
      if (x.total_received) hint.appendChild(document.createTextNode(" · received " + amount(x.total_received) + " in total"));
      return tile(label, amount(x.balance), hint);
    }
    box.appendChild(fund("Dev fund", f.dev_fund));
    box.appendChild(fund("Liquidity pool fund", f.lp_fund));
    box.appendChild(tile("Mining reward per block", amount(f.block_reward),
      "70% of a " + amount(f.block_subsidy) + " subsidy; the other 30% is the staking budget"));
    var days = Number(f.blocks_to_halving) / 1440;
    box.appendChild(tile("Next halving", "In " + num(f.blocks_to_halving) + " blocks",
      "At block " + num(f.next_halving_height) + (isFinite(days) ? ", about " + num(Math.round(days)) + " days at one block a minute" : "")));
    box.appendChild(tile("Issued so far", (f.issued_pct || "–") + "%", amount(f.issued) + " of " + amount(f.max)));
  }

  // The staking panel: the rate, how much is staked, who's validating, and
  // the reserve that keeps the yield inside its 1%–35% band.
  function staking(s, f) {
    var box = $("ex-staking");
    if (!box) return;
    box.textContent = "";
    if (!s) { box.appendChild(el("p", "Not available right now.", "live-status")); return; }
    var live = s.apr_bp !== undefined;
    box.appendChild(tile("Staking rate", live ? pct(s.apr_bp) : "–",
      live ? "A year, held in a 1%–35% band" : "Starts once voting is active"));
    var stakedStr = s.staked !== undefined ? s.staked : s.total_staked;
    var share = null, st = Number(stakedStr), sup = Number(s.supply);
    if (isFinite(st) && isFinite(sup) && sup > 0) share = (st / sup * 100).toFixed(1) + "% of all coins";
    box.appendChild(tile("Total staked", amount(stakedStr), share));
    var vc = s.validator_count !== undefined ? s.validator_count : s.stake_count;
    box.appendChild(tile("Validators", num(vc), "A committee of 5 votes on each block"));
    var reserve = f && f.staking_reserve !== undefined ? f.staking_reserve
      : f && f.reserve !== undefined ? f.reserve
      : s.staking_reserve !== undefined ? s.staking_reserve : undefined;
    box.appendChild(tile("Staking reserve", reserve !== undefined ? amount(reserve) : "–",
      "Fills from yield over 35%; defends the 1% floor when yield runs low"));
  }

  // The latest blocks, or an older page of them.
  var blocksBefore = null;

  function loadBlocks() {
    var asked = blocksBefore;
    var path = "/blocks?limit=" + BLOCKS_PAGE + (asked === null ? "" : "&before=" + asked);
    return get(path).then(function (blocks) {
      if (asked !== blocksBefore) return;
      blocks = Array.isArray(blocks) ? blocks : [];
      var list = $("ex-blocks"); list.textContent = "";
      list.appendChild(table(["Height", "Hash", "Mined with", "Transactions", "Time"], blocks.map(function (b) {
        return [link(num(b.height), "block", b.height), link(short(b.hash), "block", b.hash), LANES[b.algo] || String(b.algo), num(b.tx_count), ago(b.time)];
      })));
      var pager = el("div", null, "live-pager");
      var first = blocks.length ? blocks[0].height : null;
      var last = blocks.length ? blocks[blocks.length - 1].height : null;
      pager.appendChild(button("← Newer", function () {
        var b = first + 1 + BLOCKS_PAGE;
        blocksBefore = tipHeight !== null && b > tipHeight ? null : b;
        loadBlocks();
      }, blocksBefore === null || first === null));
      pager.appendChild(button("Older →", function () { blocksBefore = last; loadBlocks(); }, last === null || last === 0));
      if (blocksBefore !== null) pager.appendChild(button("Latest", function () { blocksBefore = null; loadBlocks(); }));
      list.appendChild(pager);
    }).catch(function () {
      if (asked !== blocksBefore) return;
      var list = $("ex-blocks");
      list.appendChild(el("p", "Couldn't load those blocks right now. Try again in a minute.", "live-status live-warn"));
    });
  }

  function explorer() {
    var form = $("search");
    form.addEventListener("submit", function (e) {
      e.preventDefault();
      var q = $("q").value.trim();
      history.pushState(null, "", q ? "/explorer?q=" + encodeURIComponent(q) : "/explorer");
      show();
    });
    window.addEventListener("popstate", show);
    show();

    function refresh() {
      Promise.all([get("/summary"), get("/funds").catch(function () { return null; })]).then(function (res) {
        var s = res[0];
        if (!s) { offline("ex-status"); return; }
        tipHeight = typeof s.height === "number" ? s.height : null;
        status("ex-status", NETWORK + " · updated " + new Date().toLocaleTimeString() + " · refreshes every 30 seconds");
        var tiles = $("ex-tiles"); tiles.textContent = "";
        tiles.appendChild(tile("Block height", num(s.height), s.time ? "Last block " + ago(s.time) : null));
        tiles.appendChild(tile("Final up to", num(s.finalized_height), "Never rewritten past this block"));
        tiles.appendChild(tile("Coins issued", amount(s.supply), "Of 21,000,000 KSTD"));
        var stakeHint = s.apr_bp !== undefined ? "Earning " + pct(s.apr_bp) + " a year"
          : s.stake_count !== undefined ? num(s.stake_count) + (s.stake_count === 1 ? " stake" : " stakes") + " · rewards start once voting starts"
          : null;
        tiles.appendChild(tile("Staked", amount(s.staked !== undefined ? s.staked : s.total_staked), stakeHint));
        var lanes = $("ex-lanes"); lanes.textContent = "";
        lanes.appendChild(table(["Lane", "Network hashrate", "Difficulty", "Blocks (last 100)"], laneRows(s.lanes)));
        funds(res[1]);
        staking(s, res[1]);
        // An older page stays put; the latest one follows the chain.
        if (blocksBefore === null) return loadBlocks();
      }).catch(function () { offline("ex-status"); });
    }
    refresh();
    setInterval(refresh, REFRESH_MS);
  }

  // ---------- Mining pools ----------
  function pools() {
    function refresh() {
      Promise.all([get("/summary"), get("/pools")]).then(function (res) {
        var s = res[0], list = res[1];
        if (!s) { offline("pl-status"); return; }
        status("pl-status", NETWORK + " · updated " + new Date().toLocaleTimeString() + " · refreshes every 30 seconds");
        var lanes = $("pl-lanes"); lanes.textContent = "";
        lanes.appendChild(table(["Lane", "Network hashrate", "Difficulty", "Blocks (last 100)"], laneRows(s.lanes)));
        if (!Array.isArray(list)) return;
        var rows = $("pl-pools"); rows.textContent = "";
        rows.appendChild(table(["Pool", "Pool hashrate", "Miners", "Blocks (24 h)", "Last block", "Fee", "Min payout"], list.map(function (p) {
          var name = el("span"); name.appendChild(el("strong", p.name));
          if (p.official) name.appendChild(el("span", " Official", "live-tag"));
          var rate = el("span", null, "mono");
          var hr = p.hashrate || {}, wk = p.workers || {};
          // Only the lanes mining now, or with a miner just connected; a
          // dash when none is.
          var active = Object.keys(hr).concat(Object.keys(wk).filter(function (k) { return !(k in hr); }))
            .filter(function (k) { return Number(hr[k]) > 0 || Number(wk[k]) > 0; });
          if (!active.length) {
            rate.appendChild(document.createTextNode("–"));
          } else {
            active.forEach(function (k, i) {
              if (i) rate.appendChild(el("br"));
              var line = (LANES[k] ? LANES[k].split(" ")[0] : k) + " " + hashrate(hr[k] || 0);
              if (wk[k] != null) {
                var n = Number(wk[k]);
                line += " · " + n + (n === 1 ? " worker" : " workers");
              }
              rate.appendChild(document.createTextNode(line));
            });
          }
          var last = p.last_block_secs == null ? "–" : ago(p.last_block_secs);
          return [name, rate, num(p.miners), num(p.blocks_24h), last, pct(p.fee_bp), amount(p.min_payout)];
        })));
        var off = list.filter(function (p) { return p.official; })[0];
        if (off && off.stratum) {
          var conn = $("pl-connect"); conn.textContent = "";
          Object.keys(off.stratum).forEach(function (k) {
            var li = el("li");
            li.appendChild(el("span", (LANES[k] || k) + ": "));
            li.appendChild(el("code", off.stratum[k]));
            conn.appendChild(li);
          });
        }
      }).catch(function () { offline("pl-status"); });
    }
    refresh();
    setInterval(refresh, REFRESH_MS);
  }

  // ---------- Network ----------
  // Totals only. `/network` (docs/design/public-api.md) carries the seed
  // servers' node counts; until it answers, those parts say so and the rest
  // comes from `/summary` and the blocks. No visitor data is sent anywhere
  // but this site and its API, and the map is drawn from a file on this
  // site (no map service).
  var MIN_COUNTRY = 3;
  var DAY_BLOCKS = 1440;
  // Which network the page shows: mainnet by default only once it has at
  // least MAINNET_DEFAULT_AT community nodes (owner, 2026-12-09); until
  // then the testnet, labelled as such.
  var NW_APIS = {
    testnet: "https://api.keysteadcoin.com/testnet/v1",
    mainnet: "https://api.keysteadcoin.com/mainnet/v1",
  };
  var MAINNET_DEFAULT_AT = 10;
  var nwNet = null;
  var nwChosen = false;
  var mainnetUp = false;
  var SVG_NS = "http://www.w3.org/2000/svg";
  var world = null;
  var worldTried = false;
  var lastCounts = {};

  function svg(tag, attrs) {
    var e = document.createElementNS(SVG_NS, tag);
    Object.keys(attrs || {}).forEach(function (k) { e.setAttribute(k, String(attrs[k])); });
    return e;
  }

  function loadWorld() {
    if (world || worldTried) return Promise.resolve(world);
    worldTried = true;
    return fetch("/assets/world.json").then(function (r) { return r.ok ? r.json() : null; }).then(function (w) {
      var ok = w && typeof w.land === "string" && /^[MLZ0-9 .\-]*$/.test(w.land) &&
        typeof w.width === "number" && typeof w.height === "number" && w.points && typeof w.points === "object";
      world = ok ? w : null;
      return world;
    }, function () { return null; });
  }

  function countable(n) {
    return typeof n === "number" && isFinite(n) && n >= 0 && Math.floor(n) === n;
  }

  // The countries as shown: checked, any under MIN_COUNTRY folded into
  // "Other" here too (the server already does), biggest first.
  function countryList(net) {
    var list = net && Array.isArray(net.countries) ? net.countries : null;
    if (!list) return null;
    var other = 0, shown = [];
    list.forEach(function (c) {
      if (!c || !countable(c.count)) return;
      if (c.code === "other" || typeof c.code !== "string" || !/^[A-Z]{2}$/.test(c.code) || c.count < MIN_COUNTRY) {
        other += c.count;
      } else {
        shown.push({ code: c.code, count: c.count });
      }
    });
    shown.sort(function (a, b) { return b.count - a.count || (a.code < b.code ? -1 : 1); });
    return { shown: shown, other: other };
  }

  function countryName(code) {
    var p = world && world.points[code];
    return p && typeof p[0] === "string" ? p[0] : code;
  }

  function nodesWord(n) { return num(n) + (n === 1 ? " node" : " nodes"); }

  function drawMap(countries) {
    var box = $("nw-map");
    box.textContent = "";
    if (!world || !countries) {
      box.appendChild(el("p", countries ? "Map unavailable right now. The numbers are in the table." : "Map unavailable: node counts by country aren't published yet.", "nw-soon"));
      return;
    }
    var map = svg("svg", {
      viewBox: "0 0 " + world.width + " " + world.height,
      role: "img",
      "aria-label": "World map of Keystead nodes by country. The same numbers are in the table.",
    });
    map.appendChild(svg("path", { d: world.land, "class": "nw-land" }));
    var tip = el("p", "Tap or hover a dot to see its country.", "nw-tip");
    tip.setAttribute("aria-live", "polite");
    var max = countries.shown.reduce(function (m, c) { return Math.max(m, c.count); }, 1);
    countries.shown.forEach(function (c) {
      var p = world.points[c.code];
      if (!Array.isArray(p) || typeof p[1] !== "number" || typeof p[2] !== "number") return;
      // Area follows the count (radius by its square root), so a big
      // country doesn't swamp the rest.
      var r = Math.max(3, 26 * Math.sqrt(c.count / max)).toFixed(1);
      var label = countryName(c.code) + ": " + nodesWord(c.count);
      var ring = svg("circle", { cx: p[1], cy: p[2], r: r, "class": "nw-ring" });
      var dot = svg("circle", { cx: p[1], cy: p[2], r: r, "class": "nw-dot", tabindex: 0, "aria-label": label });
      var title = svg("title");
      title.textContent = label;
      dot.appendChild(title);
      function say() { tip.textContent = label; }
      dot.addEventListener("mouseenter", say);
      dot.addEventListener("focus", say);
      dot.addEventListener("click", say);
      if (lastCounts[c.code] !== undefined && c.count > lastCounts[c.code]) ring.setAttribute("class", "nw-ring nw-pulse");
      map.appendChild(ring);
      map.appendChild(dot);
    });
    box.appendChild(map);
    box.appendChild(tip);
    lastCounts = {};
    countries.shown.forEach(function (c) { lastCounts[c.code] = c.count; });
  }

  function countryTable(countries) {
    var box = $("nw-countries");
    box.textContent = "";
    if (!countries) {
      box.appendChild(el("p", "Node counts by country aren't published yet.", "nw-soon"));
      return;
    }
    var rows = countries.shown.map(function (c) { return [countryName(c.code), num(c.count)]; });
    if (countries.other > 0) rows.push(["Other (countries with fewer than " + MIN_COUNTRY + ")", num(countries.other)]);
    if (!rows.length) rows.push(["No nodes counted yet", "–"]);
    box.appendChild(table(["Country", "Nodes"], rows));
  }

  function versionTable(net) {
    var box = $("nw-versions");
    box.textContent = "";
    var list = net && Array.isArray(net.versions) ? net.versions.filter(function (v) {
      return v && typeof v.version === "string" && /^\d{1,3}\.\d{1,3}\.\d{1,3}$|^other$/.test(v.version) && countable(v.share_bp) && v.share_bp <= 10000;
    }) : null;
    if (!list) {
      box.appendChild(el("p", "Version adoption isn't published yet.", "nw-soon"));
      return;
    }
    box.appendChild(table(["Release", "Share of counted nodes"], list.map(function (v) {
      return [v.version === "other" ? "Other or unknown" : v.version, pct(v.share_bp)];
    })));
  }

  function duration(secs) {
    if (!isFinite(secs) || secs < 0) return "–";
    if (secs < 90) return Math.round(secs) + " s";
    if (secs < 5400) return Math.round(secs / 60) + " min";
    if (secs < 172800) return Math.round(secs / 3600) + " h";
    return Math.round(secs / 86400) + " days";
  }

  function communityOf(net) {
    return net && net.nodes && countable(net.nodes.community) ? net.nodes.community : 0;
  }

  // The network label and the Testnet / Mainnet switch.
  function showNetwork(refresh) {
    var label = $("nw-net");
    if (nwNet === "testnet") {
      label.textContent = "Testnet: these are the test network's numbers. Test coins have no value.";
      label.className = "live-status live-warn";
    } else {
      label.textContent = "Mainnet.";
      label.className = "live-status";
    }
    var box = $("nw-switch");
    box.textContent = "";
    ["testnet", "mainnet"].forEach(function (n) {
      var b = el("button", n === "testnet" ? "Testnet" : "Mainnet", "nw-switch-btn");
      b.type = "button";
      b.setAttribute("aria-pressed", String(nwNet === n));
      b.disabled = n === "mainnet" && !mainnetUp;
      b.addEventListener("click", function () {
        if (nwNet === n) return;
        nwNet = n;
        nwChosen = true;
        lastCounts = {};
        refresh();
      });
      box.appendChild(b);
    });
  }

  function network() {
    function refresh() {
      // Mainnet shown by default once it has enough community nodes; the
      // reader's own choice stays.
      var choosing = nwChosen ? Promise.resolve(null) : getAt(NW_APIS.mainnet, "/network").catch(function () { return null; });
      choosing.then(function (main) {
        if (!nwChosen) {
          mainnetUp = !!(main && typeof main === "object");
          nwNet = communityOf(main) >= MAINNET_DEFAULT_AT ? "mainnet" : "testnet";
        }
        NETWORK = nwNet === "mainnet" ? "Mainnet" : "Testnet";
        showNetwork(refresh);
        return load(NW_APIS[nwNet]);
      });
    }
    function load(base) {
      return Promise.all([
        getAt(base, "/summary"),
        getAt(base, "/network").catch(function () { return null; }),
        loadWorld(),
      ]).then(function (res) {
        var s = res[0], net = res[1] && typeof res[1] === "object" ? res[1] : null;
        if (!s) {
          unreachable();
          return;
        }
        var height = typeof s.height === "number" ? s.height : null;
        var dayAgo = height !== null && height > DAY_BLOCKS ? getAt(base, "/block/" + (height - DAY_BLOCKS)).catch(function () { return null; }) : Promise.resolve(null);
        return dayAgo.then(function (old) {
          status("nw-status", NETWORK + " · updated " + new Date().toLocaleTimeString() + " · refreshes every 30 seconds" +
            (net ? "" : " · node counts from the seed servers aren't published yet"));

          // Nodes.
          var countries = countryList(net);
          var nodes = net && net.nodes && countable(net.nodes.community) && countable(net.nodes.founder) ? net.nodes : null;
          var t = $("nw-node-tiles");
          t.textContent = "";
          var dayText = net && typeof net.day === "string" && /^\d{4}-\d{2}-\d{2}$/.test(net.day) ? net.day : null;
          t.appendChild(tile("Nodes online", nodes ? num(nodes.community) + " community, " + num(nodes.founder) + " founder-run" : "Not yet",
            nodes ? "Seen on " + (dayText ? dayText + " (UTC)" : "the last full day") +
              (countable(nodes.seeds) ? " by " + nodes.seeds + (nodes.seeds === 1 ? " seed server" : " seed servers") : "")
              : "Shown once the seed servers publish their totals"));
          var reach = nodes && countable(nodes.reachable) ? nodes.reachable : null;
          t.appendChild(tile("Reachable public nodes", reach !== null ? num(reach) : "Not yet",
            reach !== null ? "Community nodes a seed could connect to from outside: the ones new nodes can find" : null));
          t.appendChild(tile("Countries", countries ? num(countries.shown.length) + (countries.other > 0 ? " + other" : "") : "Not yet",
            countries ? "With at least " + MIN_COUNTRY + " nodes each" : null));
          drawMap(countries);
          countryTable(countries);

          // Activity.
          var a = $("nw-activity");
          a.textContent = "";
          var active = (net && net.active_wallets) || s.active_wallets || null;
          if (active && countable(active.addresses_30d) && countable(active.unspent_stakes)) {
            a.appendChild(tile("Active addresses (30 days)", num(active.addresses_30d + active.unspent_stakes),
              num(active.addresses_30d) + " addresses that moved coins, plus " + num(active.unspent_stakes) + " stakes. One wallet uses many addresses, so this is more than the number of people."));
          } else {
            a.appendChild(tile("Active addresses (30 days)", "Not yet", "Addresses with a payment in the last 30 days, plus stakes, counted from the chain"));
          }
          var span = old && typeof old.time === "number" && typeof s.time === "number" ? s.time - old.time : null;
          if (span && span > 0) {
            var avg = span / DAY_BLOCKS;
            a.appendChild(tile("Blocks per day", num(Math.round(86400 / avg)), "Over the last " + num(DAY_BLOCKS) + " blocks · the target is 1,440"));
            a.appendChild(tile("Average block time", duration(avg), "The target is 60 s · from the blocks' own timestamps"));
          } else {
            a.appendChild(tile("Blocks per day", "–", "Needs a day of blocks"));
          }

          // Mining.
          var lanes = $("nw-lanes");
          lanes.textContent = "";
          lanes.appendChild(table(["Lane", "Network hashrate", "Blocks (last 100)"], (Array.isArray(s.lanes) ? s.lanes : []).map(function (l) {
            return [LANES[l.algo] || String(l.algo), hashrate(l.hashrate_hps), pct(l.share_bp)];
          })));

          // Finality and staking.
          var f = $("nw-finality");
          f.textContent = "";
          var fin = typeof s.finalized_height === "number" ? s.finalized_height : null;
          f.appendChild(tile("Final up to block", fin !== null ? num(fin) : "Not yet", "Final blocks are never rewritten"));
          if (fin !== null && height !== null) {
            var behind = Math.max(0, height - fin);
            f.appendChild(tile("Behind the tip", num(behind) + (behind === 1 ? " block" : " blocks"),
              "About " + duration(behind * 60) + " of blocks not final yet"));
          }
          var signing = net && net.finality && countable(net.finality.signing_bp) && net.finality.signing_bp <= 10000 ? net.finality.signing_bp : null;
          f.appendChild(tile("Validators signing", signing !== null ? pct(signing) + " of stake" : "Not yet",
            signing !== null ? "Share of finality stake that signed the latest checkpoint" :
              (countable(s.validator_count) ? num(s.validator_count) + " stakes are old enough to sign" : null)));
          f.appendChild(tile("Total staked", amount(s.total_staked !== undefined ? s.total_staked : s.staked),
            countable(s.stake_count) ? num(s.stake_count) + (s.stake_count === 1 ? " stake" : " stakes") : null));
          f.appendChild(tile("Staking rate (APR)", s.apr_bp !== undefined && s.apr_bp !== null ? pct(s.apr_bp) : "Not yet",
            "Varies from 1% to 35% a year: the fewer stakers, the higher"));

          versionTable(net);
        });
      }).catch(unreachable);
    }
    // The API is down: what was shown stays (the status line says it's
    // out of date); a part never filled says so instead of staying blank.
    function unreachable() {
      offline("nw-status");
      ["nw-node-tiles", "nw-countries", "nw-activity", "nw-lanes", "nw-finality", "nw-versions"].forEach(function (id) {
        var box = $(id);
        if (box && !box.firstChild) box.appendChild(el("p", "Unavailable right now.", "nw-soon"));
      });
      var map = $("nw-map");
      if (map && !map.querySelector("svg")) {
        map.textContent = "";
        map.appendChild(el("p", "Map unavailable right now.", "nw-soon"));
      }
    }
    refresh();
    setInterval(refresh, REFRESH_MS);
  }

  var page = document.body.getAttribute("data-page");
  if (page === "explorer") explorer();
  if (page === "pools") pools();
  if (page === "network") network();
})();
