// Smoke tests: one per Simple-mode flow, run against a fake of the Rust
// side. They check that each flow can be completed and says what it should.
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { BITCOIN, Bitcoin, btcDollars, LITECOIN } from "./screens/Bitcoin";
import { coinNet, formatRate } from "./screens/Main";
import { setShownNetwork } from "./testCoins";
import type {
  BtcScheduledItem,
  BtcSendPreview,
  BtcStatus,
  Channel,
  ChannelMessage,
  ChatContact,
  SolHistory,
  EthHistory,
  EthHistoryItem,
  ChatGroup,
  ChatGroupMember,
  ChatGroupMessage,
  ChatMessage,
  GettingReady,
  GpuIntensity,
  HistoryItem,
  Overview,
  RawTx,
  InheritanceInfo,
  StakeCheck,
  SendPreview,
  Status,
  TxDetails,
  XmrHistoryItem,
} from "./api";

/** The fake chat: what the Rust side would hold. */
type FakeChat = {
  ready: boolean;
  canSetUp: boolean;
  name: string;
  relays: string[];
  problems: string[];
  restoreFinds: boolean;
  otherChat: boolean;
  /** The network's project relays (testnet's seed servers). */
  projectRelays: string[];
  contacts: ChatContact[];
  messages: Record<number, ChatMessage[]>;
  groups: ChatGroup[];
  groupMessages: Record<number, ChatGroupMessage[]>;
  /** The official channels as Rust lists them, and their checked posts. */
  channels: Channel[];
  channelPosts: Record<string, ChannelMessage[]>;
};

function channel(id: string, name: string, extra: Partial<Channel> = {}): Channel {
  return {
    id,
    name,
    sub: "",
    kind: id === "dev" ? "team" : "open",
    can_post: id !== "dev",
    can_vote: id === "ideas" || id === "requests",
    unread: 0,
    note: null,
    problem: null,
    ...extra,
  };
}

function channelPost(extra: Partial<ChannelMessage>): ChannelMessage {
  return {
    id: "00".repeat(32),
    author: "Member 3f9a2c",
    team: false,
    mine: false,
    text: "",
    time: 1791849000,
    votes: null,
    my_vote: false,
    ...extra,
  };
}

/** Regtest with relays: every channel works. */
function workingChannels(): Channel[] {
  return [
    channel("dev", "Keystead Developers", { sub: "Updates from the team", unread: 1 }),
    channel("general", "General chat", { sub: "Meet other Keystead users" }),
    channel("ideas", "Suggestions", { sub: "Ideas for Keystead, with votes" }),
    channel("requests", "New coin and token requests", { sub: "Vote on what gets added to Trade" }),
  ];
}

function newChat(): FakeChat {
  return {
    ready: true,
    canSetUp: false,
    name: "Alex",
    relays: ["relay.example.org:9333"],
    problems: [],
    restoreFinds: true,
    otherChat: false,
    projectRelays: [],
    contacts: [],
    messages: {},
    groups: [],
    groupMessages: {},
    channels: workingChannels(),
    channelPosts: {
      dev: [channelPost({ id: "d1".repeat(32), author: "Keystead team", team: true, text: "Testnet v0.5 is live." })],
      ideas: [channelPost({ id: "i1".repeat(32), text: "Price alerts on the home screen.", votes: 4 })],
    },
  };
}

function member(id: string, name: string, extra: Partial<ChatGroupMember> = {}): ChatGroupMember {
  return {
    id,
    name,
    contact: null,
    admin: false,
    you: false,
    linked: true,
    safety_code: `${id}111 22222 33333`,
    ...extra,
  };
}

const ME = member("me", "Alex", { you: true });

function group(id: number, name: string, extra: Partial<ChatGroup> = {}): ChatGroup {
  return {
    id,
    name,
    admin: false,
    admin_name: "Sam",
    state: "joined",
    members: [ME, member("sam", "Sam", { admin: true, contact: 1 })],
    invited: 0,
    needs_check: false,
    unread: 0,
    waiting: 0,
    ...extra,
  };
}

function groupMessage(extra: Partial<ChatGroupMessage> = {}): ChatGroupMessage {
  return {
    id: "cc".repeat(16),
    outgoing: false,
    from: "Sam",
    member: "sam",
    sent_at: 1791849700,
    stored_at: 1791849700,
    text: "Hi all",
    ...extra,
  };
}

function contact(id: number, name: string, extra: Partial<ChatContact> = {}): ChatContact {
  return {
    id,
    name,
    confirmed: true,
    needs_reconnect: false,
    reconnecting: false,
    no_answer: false,
    pending: 0,
    waiting: 0,
    unread: 0,
    safety_code: "12345 67890 11121 31415",
    ...extra,
  };
}

function message(extra: Partial<ChatMessage>): ChatMessage {
  return {
    warning: null,
    id: "aa".repeat(16),
    outgoing: false,
    sent_at: 1791849700,
    stored_at: 1791849700,
    kind: "text",
    text: "",
    coin: null,
    amount: null,
    address: null,
    payable: false,
    answered: false,
    ...extra,
  };
}

const ADDRESS = "rkstd1qzyu87tmh67uht2muvvak655ztehn5whqc2dfqf27ymdph2qrv77srt4m84";
const WORDS = Array.from({ length: 12 }, (_, i) => `word${i + 1}`);
// The fake's public word list: the test words, plus one real word.
const WORD_LIST = [...WORDS, "abandon"];

/** The fake updater's state, as update_status answers it. */
function updateStatusOf(state: { updateConfigured: boolean; updateAutoCheck: boolean; updateReady: boolean }) {
  return {
    current_version: "0.4.1",
    configured: state.updateConfigured,
    off_reason: state.updateConfigured ? null : "Updates switch on once this build has the team's release key.",
    auto_check: state.updateAutoCheck,
    checking: false,
    last_checked: state.updateConfigured ? Math.floor(Date.now() / 1000) - 120 : null,
    available: state.updateReady ? { version: "0.4.2", notes: "Chat channels open.\nFaster sync." } : null,
    downloaded: state.updateReady,
    problem: null,
    install_note: "Mining and staking votes pause for about a minute while Keystead restarts.",
  };
}

const fake = vi.hoisted(() => ({
  state: {
    exists: false,
    unlocked: false,
    confirmed: false,
    mining: false,
    paused: null as string | null,
    minerPreparing: false,
    minerLowMemory: false,
    /** The CPU lane is held at the cap (RandomX has 40 of the last 100 blocks). */
    minerCapped: false,
    gpuCapped: false,
    /** The graphics card is building its dataset (DAG). */
    gpuPreparing: false,
    /** Which lanes the chain has room for while one is capped. */
    laneRoom: null as { cpu: boolean; gpu: boolean } | null,
    /** Tenths of a GB to free for fast mode. */
    memoryToFree: null as number | null,
    suggestedThreads: null as number | null,
    /** A pool's share counts for the CPU lane (null: mining solo). */
    minerShares: null as { accepted: number; rejected: number } | null,
    /** Mining waits for launch (ADR 0126): the launch time, Unix seconds. */
    minerWaitingForLaunch: null as number | null,
    /** The CPU lane's last problem, as the node said it. */
    minerProblem: null as string | null,
    /** Updates (Settings → Updates): the release key is set in this build. */
    updateConfigured: false,
    updateAutoCheck: true,
    /** A newer version was downloaded and its signature checked. */
    updateReady: false,
    announcements: [] as { id: number; level: "info" | "important" | "critical"; text: string; issued: number; expires: number; dismissable: boolean; can_update_now: boolean }[],
    networkWarning: null as string | null,
    /** The network the status names: test coins show no dollars (owner, 2026-12-20). */
    statusNetwork: "regtest",
    /** What miningPools() lists (test networks: the official pool's stats). */
    pools: [
      {
        id: "official",
        name: "Keystead official pool",
        note: "Fee funds dev and liquidity · PPLNS",
        cpuRate: "411 kH/s",
        gpuRate: "1.90 GH/s",
        feeBp: 100 as number | null,
        shareBp: 3400 as number | null,
        miners: 4 as number | null,
        minPayout: "10 KSTD",
        official: true,
        cpuUrl: "stratum+tcp://127.0.0.1:3333",
        gpuUrl: "stratum+tcp://127.0.0.1:3333",
        asic: [
          { algo: "sha256d", url: "stratum+tcp://127.0.0.1:3334", rate: "120 TH/s", startDifficulty: "65,536", minDifficulty: "64", parent: "BTC" },
          { algo: "scrypt", url: "stratum+tcp://127.0.0.1:3335", rate: "9.00 GH/s", startDifficulty: "65,536", minDifficulty: "64", parent: "LTC" },
        ] as { algo: string; url: string; rate: string; startDifficulty: string; minDifficulty: string; parent: string | null }[],
      },
    ],
    /** The pool addresses the last Start mined for (null: solo). */
    minerPool: null as { cpu: string; gpu: string } | null,
    /** The mining address's link to the official pool. */
    poolLink: {
      linked: false,
      linkedBtc: null as string | null,
      linkedLtc: null as string | null,
      btc: "tb1qbtcaddress" as string | null,
      ltc: "tltc1qltcaddress" as string | null,
      confirmed: null as boolean | null,
    },
    /** What the official pool holds for this wallet, as it says (null: unreadable). */
    poolHoldings: null as
      | { coins: { coin: string; maturing: string; owed: string; inPayout: string; any: boolean; addressSet: boolean }[] }
      | null,
    gpuPool: null as string | null,
    gpus: [] as string[],
    /** The GPU whose temperature can be read (Simple mode mines on it). */
    autoGpu: null as number | null,
    gpuMining: false,
    gpuIndex: 0,
    gpuIntensity: "medium" as GpuIntensity,
    gpuPaused: null as string | null,
    arriving: false,
    overviewStuck: false,
    answerOverview: null as null | (() => void),
    staked: false,
    unlocking: false,
    chosen: false,
    advanced: false,
    textSize: "normal" as "normal" | "large" | "larger",
    contrast: false,
    theme: "system" as "system" | "light" | "dark",
    connection: "ok" as "ok" | "syncing" | "offline" | "stuck",
    empty: false,
    waiting: false,
    waitingReady: false,
    limit: "1000" as string | null,
    pendingLimit: undefined as string | null | undefined,
    usdLimit: "1000" as string | null,
    usdPendingLimit: undefined as string | null | undefined,
    priceFeedOn: true,
    priceFeedOffAt: null as number | null,
    btcOn: false,
    // Litecoin (phase 8 L4): off by default.
    ltcOn: false,
    ltcSent: false,
    // A Litecoin restore checking history from SegWit (LTC review M-4).
    ltcRestoring: null as { block: number; of: number } | null,
    // SOL (phase 8 S2): off by default; "ok" or "disagree" when on.
    solOn: false,
    solSync: "ok",
    solHistory: null as SolHistory | null,
    // Overrides the network strip's lanes and cap reading, when set.
    networkOverride: null as Partial<NonNullable<Overview["network"]>> | null,
    /** Home's earned totals: [24 hours, 7 days]. */
    earned: null as [string, string] | null,
    // ETH and USDC (ADR 0098): off by default; payments on their way listed.
    ethOn: false,
    ethHistory: null as EthHistory | null,
    // XMR (ADR 0098): off by default; a restored wallet first asks when it was made.
    xmrOn: false,
    xmrOwnNode: null as string | null,
    /** An own node chosen and waiting out its 24 hours (XMR review #3). */
    xmrOwnNodeWaiting: null as string | null,
    /** Faster's rate capped at the wallet's most (XMR review #7). */
    xmrFeeCapped: false,
    xmrNeedsStart: false,
    xmrRingRetry: false,
    xmrStartTime: null as number | null,
    xmrReceives: 0,
    xmrHistory: [] as XmrHistoryItem[],
    xmrScreenProtected: null as boolean | null,
    xmrScreenWorks: true,
    /** The fee priority the last XMR send was prepared at. */
    xmrPriority: null as string | null,
    ethWaiting: [] as { id: string; nonce: number; asset: string; amount: string; to: string; minutes: number; cancelled: boolean; max_fee: string }[],
    btcPriceFresh: true,
    btcReady: null as GettingReady | null,
    btcFeeNote: null as string | null,
    btcLookalike: null as string | null,
    btcSent: false,
    btcWaiting: [] as BtcScheduledItem[],
    btcSpedUp: null as string | null,
    ltcSpedUp: null as string | null,
    checkedAt: 1791849000 as number | null,
    notifyReceived: true,
    notifyRewards: false,
    notifyAmounts: false,
    notifyChat: true,
    // ADR 0095: names and labels.
    contacts: [] as { address: string; name: string }[],
    ownAddrs: [] as { address: string; label: string | null; paid: boolean; current: boolean }[],
    stakeNames: {} as Record<string, string>,
    // ADR 0075: the stake's helper node ("" = none), and one waiting.
    delegatedTo: "",
    delegationPending: null as string | null,
    chat: null as unknown as FakeChat,
    scanFinds: true,
    scanPlain: false,
    detailsGone: false,
    detailsSelf: false,
    lastSend: null as null | { feePerByte: number | null; coins: string[] },
    droppedWaiting: false,
    consoleLines: [] as string[],
    light: false,
    doubt: false,
    unstaked: false,
    checkupGate: null as null | Promise<void>,
    conflict: false,
    lagging: false,
    unavailable: false,
    unstakeFails: false,
    selfPay: false,
    manyCoins: false,
    notStarted: false,
    burned: false,
    finality: "on" as "on" | "watching" | "confirming" | "conflict" | "stopped" | "off",
    /** While "confirming": seed servers confirming the chain (ADR 0120). */
    confirmingSeeds: 1,
    /** While "confirming": seed servers connected at all. */
    seedsConnected: 2,
    /** The release pins seed keys (false: mainnet until its seeds exist). */
    seedsPinned: true,
    /** While "watching": the long watch (ADR 0120). */
    longWatch: false,
    keyChanged: false,
    trusted: null as string | null,
    check: {} as Partial<StakeCheck>,
    approved: null as string | null,
    approveFails: false,
    saved: { mode: "full", nodes: [] } as {
      mode: "full" | "light";
      nodes: string[];
      accept_connections?: boolean;
      upnp_off?: boolean;
    },
    seeds: [] as string[],
    restarted: false,
    family: null as null | { threshold: number; count: number; created_at: number; holders: { name: string; given: boolean }[]; files: string[] },
    inheritance: null as null | InheritanceInfo,
    lastPlan: null as null | { heirCode: string; waitBlocks: number },
    lastMove: null as null | string,
    mainnet: false,
    testnetWallet: false,
    walletHeight: 120,
    notices: [] as { id: number; time: number; kind: "received" | "reward" | "security" | "chat" | "update"; title: string; body: string; read: boolean }[],
  },
  calls: [] as string[],
}));

// The test browser has no camera or canvas: the picture step is stood in for.
vi.mock("./qrPixels", () => ({
  cameraOffered: () => true,
  pictureToFrame: () => Promise.resolve({ width: 2, height: 2, pixels: new Uint8Array(4) }),
  videoToFrame: () => ({ width: 2, height: 2, pixels: new Uint8Array(4) }),
}));

vi.mock("./api", () => {
  const overview: Overview = {
    balance: "12.5",
    spendable: "10",
    not_spendable_yet: "2.5",
    incoming: "0",
    staked: "0",
    unlocking: "0",
    maturing: "2.5",
    pending_change: "0",
    wallet_height: 120,
    chain_height: 120,
    peers: 0,
    connection: "ok",
    last_block_time: 1791849800,
    safety_problem: false,
    phrase_checked: true,
    liquidity_pool_total: "2.09760240",
    dev_fund_total: "2.09760240",
    staking_apr: "0.00",
    combine_suggested: false,
    earned_24h: "0",
    earned_7d: "0",
    figures: "verified",
    mode: "full",
    key_changed_nodes: 0,
    stake_check: null,
    balance_check: "own_node",
    finality_conflict: false,
    clock_lag_minutes: null,
    offline_too_long: false,
    // ADR 0096: each lane's rate, and the staked and voting shares.
    network: {
      lanes: [
        { algo: "sha256d", hashes_per_second: "3100000000000000000", sample_blocks: 60, blocks_of_last_100: 25 },
        { algo: "scrypt", hashes_per_second: "2400000000000", sample_blocks: 60, blocks_of_last_100: 24 },
        { algo: "randomx", hashes_per_second: "1210000", sample_blocks: 8, blocks_of_last_100: 37 },
        { algo: "kawpow", hashes_per_second: "0", sample_blocks: 0, blocks_of_last_100: 0 },
      ],
      staked_share_bp: 3820,
      voting_share_bp: 3650,
      shares_from: "verified",
      // Three lanes with at least 10 of the last 100: the cap is in force.
      cap_in_force: true,
      cap_limit: 40,
      cap_active_algos: 3,
      cap_active_blocks: 10,
    },
  };
  const history: HistoryItem[] = [
    { txid: "aa".repeat(32), outgoing: true, amount: "1.5", fee: "0.00000478", time: 1791849700, confirmations: 0, mined: false, blocks_until_spendable: 0, staking: null, staking_reward: false, possibly_cancelled: false, to_self: false, final: false },
    { txid: "bb".repeat(32), outgoing: false, amount: "3.46104452", fee: null, time: 1791849600, confirmations: 20, mined: true, blocks_until_spendable: 80, staking: null, staking_reward: false, votes: { approve: 4, of: 5 }, possibly_cancelled: false, to_self: false, final: false },
    { txid: "dd".repeat(32), outgoing: false, amount: "3.46104452", fee: null, time: 1791840000, confirmations: 140, mined: true, blocks_until_spendable: 0, staking: null, staking_reward: false, possibly_cancelled: false, to_self: false, final: false },
    { txid: "de".repeat(32), outgoing: false, amount: "0.00013268", fee: null, time: 1791839000, confirmations: 150, mined: true, blocks_until_spendable: 0, staking: null, staking_reward: true, possibly_cancelled: false, to_self: false, final: true },
    { txid: "ee".repeat(32), outgoing: false, amount: "7", fee: null, time: 1791830000, confirmations: 300, mined: false, blocks_until_spendable: 0, staking: null, staking_reward: false, possibly_cancelled: false, to_self: false, final: false },
  ];
  const call = <T,>(name: string, value: T) => {
    fake.calls.push(name);
    return Promise.resolve(value);
  };
  const { state } = fake;
  const xmrShown = () => ({
    enabled: state.xmrOn,
    start: null,
    own_node: state.xmrOwnNode,
    own_node_waiting: state.xmrOwnNodeWaiting,
    own_node_from: state.xmrOwnNodeWaiting ? 1_800_000_000 : null,
  });
  // Light mode's own checks: all well unless a test says otherwise.
  const checkOf = (): StakeCheck => ({
    label: "verified",
    work_only_from: null,
    branch: "up_to_date",
    pending_height: null,
    approval: null,
    upgrade_from: null,
    checkpoint_outdated: false,
    started_from: null,
    ...state.check,
  });
  return {
    errorText: (e: unknown) => (typeof e === "string" ? e : "Something went wrong."),
    api: {
      // Self-custody swaps (0.1.8): an empty board, no swaps, nothing held.
      swapBoard: () =>
        call("swapBoard", { available: true, note: null, problem: null, fee: "0.01", offers: [], mine: null }),
      swaps: () => call("swaps", []),
      swapHold: () => call("swapHold", null),
      swapDetail: () => call("swapDetail", null),
      postSwapOffer: () => Promise.reject("not in these tests"),
      withdrawSwapOffer: () => Promise.reject("not in these tests"),
      acceptSwapOffer: () => Promise.reject("not in these tests"),
      confirmSwapAccept: () => Promise.reject("not in these tests"),
      // Trade's test market (trade.rs; Trade shows it on test networks).
      marketInfo: () =>
        call("marketInfo", { fee_rate: "0.004", pool_fee_rate: "0.003", protocol_fee_rate: "0.001", test_market: true }),
      markets: () =>
        call("markets", [
          {
            base: "KSTD",
            quote: "BTC",
            trading: true,
            price: "0.0000007896",
            reserve_base: "110000",
            reserve_quote: "0.0868",
            depth_usd: "11000.00",
          },
        ]),
      marketBalances: () =>
        call("marketBalances", [
          { coin: "KSTD", balance: "10000", usd: "0.05" },
          { coin: "BTC", balance: "0.00600154", usd: "63317.00" },
        ]),
      previewTrade: (from: string, to: string, amount: string) =>
        call("previewTrade", {
          id: 1,
          route: [from, to],
          pay: amount,
          pay_coin: from,
          receive: "7600",
          receive_coin: to,
          minimum: "7524",
          rate: "1266666",
          fees: [{ pool: "KSTD/BTC", fee: "0.000024", coin: from }],
          price_impact_pct: "0.42",
          impact_warning: false,
          sentence: "You pay …",
        }),
      marketBook: () => call("marketBook", { asks: [], bids: [] }),
      marketOpening: () => call("marketOpening", []),
      myOrders: () => call("myOrders", []),
      // Bitcoin (ADR 0090): $60,000 a coin; 0.01 BTC and up is large.
      btcSettings: () => call("btcSettings", { enabled: state.btcOn, keep_in_tray: false }),
      setBtcSettings: (
        s: { enabled: boolean; keep_in_tray: boolean },
        password: string | null = null,
      ) => {
        // As Rust: turning Bitcoin off needs the password.
        if (state.btcOn && !s.enabled && password !== "right password") {
          return Promise.reject("Turning Bitcoin off needs your password.");
        }
        state.btcOn = s.enabled;
        return call("setBtcSettings", s);
      },
      btcStatus: () =>
        call<BtcStatus>("btcStatus", {
          available: true,
          enabled: state.btcOn,
          running: state.btcOn,
          spendable: "0.05",
          not_spendable_yet: "0.03",
          incoming: "0.01",
          change: "0",
          maturing: "0",
          confirming: "0.02",
          confirming_words:
            "received; it can be sent on after 2 more blocks (about 20 minutes), once it is very unlikely to be reversed",
          confirmations_needed: 3,
          tip_height: 200,
          sync: "ok",
          sync_words: "Up to date with the Bitcoin network.",
          price_usd: "60000.00",
          price_fresh: state.btcPriceFresh,
          network: "regtest",
        }),
      btcReceive: () => call("btcReceive", { address: "bcrt1qreceivehere", qr: [[true]] }),
      btcGettingReady: () => call("btcGettingReady", state.btcReady),
      prepareBtcSend: (address: string, amount: string) =>
        call<BtcSendPreview>("prepareBtcSend", {
          address,
          amount,
          fee: Number(amount) >= 0.01 ? "" : "0.00000282",
          total: Number(amount) >= 0.01 ? "" : (Number(amount) + 0.00000282).toFixed(8),
          new_recipient: true,
          needs_wait: Number(amount) >= 0.01,
          fee_per_vbyte: 2,
          high_fee: false,
          price_note: state.btcPriceFresh
            ? null
            : "Prices are out of date, so your daily limit counts at a safer rate until they update.",
          fee_note: state.btcFeeNote,
          lookalike_of: state.btcLookalike,
        }),
      confirmBtcSend: () => {
        state.btcSent = true;
        return call("confirmBtcSend", "ff".repeat(32));
      },
      cancelBtcSend: () => call("cancelBtcSend", undefined),
      scheduleBtcSend: (address: string, amount: string) => {
        const item: BtcScheduledItem = {
          id: 7,
          address,
          amount,
          ready_at: 1791936000,
          ready: false,
          price_note: null,
        };
        state.btcWaiting = [item];
        return call("scheduleBtcSend", item);
      },
      btcScheduled: () => call("btcScheduled", state.btcWaiting),
      cancelBtcScheduled: (id: number) => {
        state.btcWaiting = state.btcWaiting.filter((w) => w.id !== id);
        return call("cancelBtcScheduled", undefined);
      },
      prepareScheduledBtcSend: () => Promise.reject("Not ready yet."),
      speedUpBtcSend: (txid: string) => {
        state.btcSpedUp = txid;
        return call("speedUpBtcSend", "ab".repeat(32));
      },
      btcHistory: () =>
        call(
          "btcHistory",
          state.btcSent
            ? [
                {
                  txid: "ff".repeat(32),
                  sent: "0.001",
                  received: "0",
                  fee: "0.00000282",
                  confirmations: 0,
                  time: 1791849700,
                  can_speed_up: true,
                  confirming: false,
                },
                // A payment in, in a block but not yet deep enough to spend.
                {
                  txid: "fe".repeat(32),
                  sent: "0",
                  received: "0.02",
                  fee: null,
                  confirmations: 1,
                  time: 1791849600,
                  can_speed_up: false,
                  confirming: true,
                },
              ]
            : [],
        ),
      btcLeftToday: () => call("btcLeftToday", "950.00"),
      // Litecoin: $58 a coin.
      ltcSettings: () => call("ltcSettings", { enabled: state.ltcOn }),
      setLtcSettings: (s: { enabled: boolean }, password: string | null = null) => {
        // As Rust: turning Litecoin off needs the password.
        if (state.ltcOn && !s.enabled && password !== "right password") {
          return Promise.reject("Turning Litecoin off needs your password.");
        }
        state.ltcOn = s.enabled;
        return call("setLtcSettings", s);
      },
      ltcStatus: () =>
        call<BtcStatus>("ltcStatus", {
          available: true,
          enabled: state.ltcOn,
          running: state.ltcOn,
          spendable: state.ltcRestoring ? "0" : "2",
          not_spendable_yet: "0",
          incoming: "0",
          change: "0",
          maturing: "0",
          confirming: "0",
          confirming_words: "",
          confirmations_needed: 6,
          tip_height: 4944000,
          sync: state.ltcRestoring ? "starting" : "ok",
          sync_words: state.ltcRestoring
            ? "Restoring Litecoin history: block 1,500,000 of 3,201,407."
            : "Up to date with the Litecoin network.",
          restoring: state.ltcRestoring,
          price_usd: "58.00",
          price_fresh: true,
          network: "testnet",
        }),
      ltcReceive: () => call("ltcReceive", { address: "tltc1qreceivehere", qr: [[true]] }),
      prepareLtcSend: (address: string, amount: string) =>
        call<BtcSendPreview>("prepareLtcSend", {
          address,
          amount,
          fee: "0.00000141",
          total: (Number(amount) + 0.00000141).toFixed(8),
          new_recipient: true,
          needs_wait: false,
          fee_per_vbyte: 1,
          high_fee: false,
          price_note: null,
          fee_note: null,
          lookalike_of: null,
        }),
      confirmLtcSend: () => {
        state.ltcSent = true;
        return call("confirmLtcSend", "ee".repeat(32));
      },
      cancelLtcSend: () => call("cancelLtcSend", undefined),
      scheduleLtcSend: () => Promise.reject("Not used here."),
      ltcScheduled: () => call("ltcScheduled", []),
      prepareScheduledLtcSend: () => Promise.reject("Not ready yet."),
      solSettings: () => call("solSettings", { enabled: state.solOn }),
      setSolSettings: (s: { enabled: boolean }) => {
        state.solOn = s.enabled;
        return call("setSolSettings", s);
      },
      solStatus: () =>
        call("solStatus", {
          available: true,
          enabled: state.solOn,
          running: state.solOn,
          spendable: "1.49934976",
          not_spendable_yet: "0.00065024",
          sync: state.solSync,
          sync_words:
            state.solSync === "ok"
              ? "Checked by 2 Solana servers run by different companies."
              : "2 Solana servers agree on this balance, but another said something else. Using your own Solana node is safest.",
          price_usd: "100.00",
          price_fresh: true,
          network: "devnet",
        }),
      prepareSolSend: (address: string, amount: string) =>
        call("prepareSolSend", {
          address,
          amount,
          fee: "0.000005",
          total: (Number(amount) + 0.000005).toFixed(9).replace(/0+$/, ""),
          new_recipient: true,
          needs_wait: Number(amount) >= 6,
          high_fee: false,
          price_note: null,
          warning: null,
        }),
      confirmSolSend: () => call("confirmSolSend", "5VERv8NMvzbJMEkV8xnrLkEaWRtSz9CosKDYjCJjBRnbJLgp8uirBgmQpjKhoR4tjF3ZpRzrFmBV6UjKdiSZkQUW"),
      cancelSolSend: () => call("cancelSolSend", undefined),
      scheduleSolSend: () => Promise.reject("Not used here."),
      solScheduled: () => call("solScheduled", []),
      prepareScheduledSolSend: () => Promise.reject("Not ready yet."),
      solHistory: () =>
        call<SolHistory>(
          "solHistory",
          state.solHistory ?? {
            items: [],
            sync: "starting",
            sync_words: "Asking Solana servers for your history…",
            incomplete: true,
            notes: [],
          },
        ),
      solReceive: () =>
        call("solReceive", { address: "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk", qr: [[true]] }),
      xmrSettings: () => call("xmrSettings", xmrShown()),
      setXmrOwnNode: (url: string | null, password?: string) => {
        if (url !== null && !/^https?:\/\//.test(url)) {
          return Promise.reject("The node address must start with http:// or https://.");
        }
        // As Rust does: back to the public nodes (or the node in use) at
        // once; another node needs the password and waits 24 hours.
        if (url === null || url === state.xmrOwnNode) {
          state.xmrOwnNode = url;
          state.xmrOwnNodeWaiting = null;
        } else if (password === undefined) {
          return Promise.reject("Using your own Monero node needs your password.");
        } else if (password !== "correct horse battery") {
          return Promise.reject(
            "Using your own Monero node needs your password, and that password is not right.",
          );
        } else {
          state.xmrOwnNodeWaiting = url;
        }
        return call("setXmrOwnNode", xmrShown());
      },
      setXmrEnabled: (enabled: boolean) => {
        state.xmrOn = enabled;
        return call("setXmrEnabled", { enabled, start: null });
      },
      setXmrScanFrom: () => Promise.reject("Not used here."),
      setXmrScanFromDate: (time: number) => {
        state.xmrStartTime = time;
        state.xmrNeedsStart = false;
        return call("setXmrScanFromDate", { enabled: state.xmrOn, start: null });
      },
      xmrStatus: () =>
        call("xmrStatus", {
          available: true,
          enabled: state.xmrOn,
          running: state.xmrOn,
          spendable: "1.25",
          locked: "0.01",
          waiting: 0,
          sync: state.xmrNeedsStart ? "needs_start" : "ok",
          sync_words: state.xmrNeedsStart
            ? "Tell the wallet about when you made it, so it can find your XMR."
            : "Up to date, checked by Monero nodes of two different operators.",
          scanned_to: state.xmrNeedsStart ? null : 2240300,
          tip: 2240300,
          scan_from: state.xmrNeedsStart ? null : 2235000,
          heavy_block: null,
          ring_retry: state.xmrRingRetry,
          price_usd: "300.00",
          price_fresh: true,
          network: "stagenet",
        }),
      xmrHistory: (limit: number) => call("xmrHistory", state.xmrHistory.slice(0, limit)),
      xmrReceive: () => {
        state.xmrReceives += 1;
        return call("xmrReceive", {
          address: `7${String(state.xmrReceives).repeat(94)}`.slice(0, 95),
          qr: [[true]],
        });
      },
      xmrPrimaryAddress: () =>
        call(
          "xmrPrimaryAddress",
          "53ePwJoJDV5ZL81653f6b3BWpU5u6XZ2SRdAaM1MxLCGDcTq6mKi9D11ZgN2hbmCdS9j66xu8Wz3J9wgiwkYssLnEExDU4i",
        ),
      xmrAllowHeavyBlock: () => call("xmrAllowHeavyBlock", undefined),
      xmrExport: (password: string, full: boolean) =>
        password !== "correct horse battery"
          ? Promise.reject("That password is not right.")
          : call("xmrExport", {
              network: "stagenet",
              address:
                "53ePwJoJDV5ZL81653f6b3BWpU5u6XZ2SRdAaM1MxLCGDcTq6mKi9D11ZgN2hbmCdS9j66xu8Wz3J9wgiwkYssLnEExDU4i",
              restore_height: 2235000,
              view_key: "ab".repeat(32),
              words: full ? Array.from({ length: 25 }, (_, i) => `word${i + 1}`).join(" ") : null,
              spend_key: full ? "cd".repeat(32) : null,
            }),
      saveXmrExport: (_p: string, full: boolean, _f: string, allowCloud: boolean) =>
        allowCloud
          ? call("saveXmrExport", { path: "C:\\Users\\me\\OneDrive\\keystead-monero-keys.json", full })
          : Promise.reject(
              "That folder looks like it is synced to the cloud (such as OneDrive, Dropbox or iCloud).",
            ),
      setScreenProtected: (on: boolean) => {
        state.xmrScreenProtected = on;
        return call("setScreenProtected", state.xmrScreenWorks);
      },
      xmrAllowRingRetry: () => {
        state.xmrRingRetry = false;
        return call("xmrAllowRingRetry", 1);
      },
      prepareXmrSend: (address: string, amount: string, priority?: string) => {
        state.xmrPriority = priority ?? null;
        return call("prepareXmrSend", {
          address,
          amount,
          max_fee: "0.01",
          total: (Number(amount) + 0.01).toString(),
          new_recipient: true,
          needs_wait: false,
          price_note: null,
          warning: null,
          fee_capped: priority === "elevated" && state.xmrFeeCapped,
        });
      },
      confirmXmrSend: () => call("confirmXmrSend", "cd".repeat(32)),
      cancelXmrSend: () => call("cancelXmrSend", undefined),
      scheduleXmrSend: () => Promise.reject("Not used here."),
      xmrScheduled: () => call("xmrScheduled", []),
      prepareScheduledXmrSend: () => Promise.reject("Not ready yet."),
      ethSettings: () => call("ethSettings", { enabled: state.ethOn }),
      setEthSettings: (s: { enabled: boolean }) => {
        state.ethOn = s.enabled;
        return call("setEthSettings", s);
      },
      ethStatus: () =>
        call("ethStatus", {
          available: true,
          enabled: state.ethOn,
          running: state.ethOn,
          eth_spendable: "0.5",
          eth_confirming: "0.1",
          usdc_spendable: "6",
          usdc_confirming: "0",
          usdc_problem: null,
          waiting: state.ethWaiting.length,
          waiting_words: null,
          sync: "ok",
          sync_words: "Checked by 2 Ethereum servers run by different companies.",
          delegation_warning: null,
          price_usd: "2000.00",
          price_fresh: true,
          network: "sepolia",
        }),
      ethReceive: () =>
        call("ethReceive", { address: "0x9858EfFD232B4033E47d90003D41EC34EcaEda94", qr: [[true]] }),
      prepareEthSend: (asset: string, address: string, amount: string) =>
        call("prepareEthSend", {
          asset,
          address,
          amount,
          fee: "0.000021",
          total: asset === "ETH" ? "0.100021" : "",
          new_recipient: true,
          needs_wait: false,
          high_fee: false,
          price_note: null,
          warning: null,
        }),
      confirmEthSend: () => {
        state.ethWaiting = [
          {
            id: `0x${"ab".repeat(32)}`,
            nonce: 0,
            asset: "USDC",
            amount: "2.5",
            to: "0x6Fac4D18c912343BF86fa7049364Dd4E424Ab9C0",
            minutes: 0,
            cancelled: false,
            max_fee: "0.0001",
          },
        ];
        return call("confirmEthSend", `0x${"ab".repeat(32)}`);
      },
      cancelEthSend: () => call("cancelEthSend", undefined),
      scheduleEthSend: () => Promise.reject("Not used here."),
      ethScheduled: () => call("ethScheduled", []),
      prepareScheduledEthSend: () => Promise.reject("Not ready yet."),
      ethWaiting: () => call("ethWaiting", state.ethWaiting),
      ethHistory: () =>
        call<EthHistory>(
          "ethHistory",
          state.ethHistory ?? {
            items: [],
            sync: "starting",
            sync_words: "Asking Ethereum servers for your history…",
            incomplete: true,
            notes: [],
          },
        ),
      prepareEthReplace: (id: string, kind: string, confirmHighFee: boolean) =>
        confirmHighFee
          ? call("prepareEthReplace", {
              id,
              kind,
              asset: "USDC",
              amount: "2.5",
              to: "0x6Fac4D18c912343BF86fa7049364Dd4E424Ab9C0",
              new_fee: "0.0002",
              extra_fee: "0.0001",
            })
          : Promise.reject(
              "the new fee could be up to 0.0002 ETH, more than this payment should cost (at most 0.0001 ETH); confirm it to go ahead",
            ),
      confirmEthReplace: () => call("confirmEthReplace", `0x${"cd".repeat(32)}`),
      cancelEthReplace: () => call("cancelEthReplace", undefined),
      speedUpLtcSend: (txid: string) => {
        state.ltcSpedUp = txid;
        return call("speedUpLtcSend", "cd".repeat(32));
      },
      ltcHistory: () =>
        call(
          "ltcHistory",
          state.ltcSent
            ? [
                {
                  txid: "ee".repeat(32),
                  sent: "0.5",
                  received: "0",
                  fee: "0.00000141",
                  confirmations: 0,
                  time: 1791849700,
                  can_speed_up: true,
                  confirming: false,
                },
              ]
            : [],
        ),
      status: () =>
        call<Status>("status", {
          network: state.statusNetwork,
          wallet_exists: state.exists,
          unlocked: state.unlocked,
          backup_confirmed: state.confirmed,
          family_available: !state.mainnet,
          swaps_live: !state.mainnet,
          market_open: false,
          testnet_wallet_here: state.mainnet && !state.exists && state.testnetWallet,
          mode: state.light ? "light" : "full",
          preferences: {
            advanced: state.advanced,
            text_size: state.textSize,
            high_contrast: state.contrast,
            theme: state.theme,
            notify_received: state.notifyReceived,
            notify_rewards: state.notifyRewards,
            notify_amounts: state.notifyAmounts,
            notify_chat: state.notifyChat,
            chosen: state.chosen,
          },
        }),
      setPreferences: (p: {
        advanced: boolean;
        text_size: "normal" | "large" | "larger";
        high_contrast: boolean;
        theme: "system" | "light" | "dark";
        notify_received: boolean;
        notify_rewards: boolean;
        notify_amounts: boolean;
        notify_chat: boolean;
        chosen: boolean;
      }) => {
        Object.assign(state, {
          notifyChat: p.notify_chat,
          notifyReceived: p.notify_received,
          notifyRewards: p.notify_rewards,
          notifyAmounts: p.notify_amounts,
          advanced: p.advanced,
          textSize: p.text_size,
          contrast: p.high_contrast,
          theme: p.theme,
          chosen: p.chosen,
        });
        return call("setPreferences", undefined);
      },
      safetyInfo: () =>
        call("safetyInfo", {
          daily_limit: state.limit,
          large_send: "100",
          left_today: state.limit,
          pending:
            state.pendingLimit === undefined
              ? null
              : { daily_limit: state.pendingLimit, large_send: "100", effective_at: 1791936000 },
          usd: {
            daily_limit: state.usdLimit,
            large_send: "200",
            left_today: state.usdLimit,
            left_today_busy: false,
            pending:
              state.usdPendingLimit === undefined
                ? null
                : { daily_limit: state.usdPendingLimit, large_send: "200", effective_at: 1791936000 },
            price_feed: state.priceFeedOn,
            price_feed_off_at: state.priceFeedOffAt,
          },
          paused: false,
          paused_until: null,
          phrase_checked_at: state.checkedAt,
        }),
      changeSafety: (limit: string | null, _large: string | null, password: string | null) => {
        const looser = limit === null || Number(limit) > Number(state.limit);
        if (!looser) {
          state.limit = limit;
          return call("changeSafety", null);
        }
        if (password !== "right password") {
          return Promise.reject("Making the limits looser needs your password, and that password is not right.");
        }
        state.pendingLimit = limit;
        return call("changeSafety", 1791936000);
      },
      cancelSafetyChange: () => {
        state.pendingLimit = undefined;
        return call("cancelSafetyChange", undefined);
      },
      changeUsdSafety: (limit: string | null, _large: string | null, password: string | null) => {
        const looser = limit === null || Number(limit) > Number(state.usdLimit);
        if (!looser) {
          state.usdLimit = limit;
          return call("changeUsdSafety", null);
        }
        if (password !== "right password") {
          return Promise.reject("Making the limits looser needs your password, and that password is not right.");
        }
        state.usdPendingLimit = limit;
        return call("changeUsdSafety", 1791936000);
      },
      cancelUsdSafetyChange: () => {
        state.usdPendingLimit = undefined;
        return call("cancelUsdSafetyChange", undefined);
      },
      setPriceFeed: (on: boolean, password: string | null) => {
        if (on) {
          state.priceFeedOn = true;
          state.priceFeedOffAt = null;
          return call("setPriceFeed", null);
        }
        if (password !== "right password") {
          return Promise.reject("Making the limits looser needs your password.");
        }
        state.priceFeedOffAt = 1791936000;
        return call("setPriceFeed", 1791936000);
      },
      startCheckup: (password: string) =>
        password === "right password"
          ? (state.checkupGate ?? Promise.resolve()).then(() => call("startCheckup", [3, 7, 12]))
          : Promise.reject("That password is not right."),
      finishCheckup: (answers: string[]) => {
        const ok = answers.join(",") === "word3,word7,word12";
        if (ok) state.checkedAt = 1791900000;
        return call("finishCheckup", ok);
      },
      cancelCheckup: () => call("cancelCheckup", undefined),
      changePassword: (current: string) =>
        current === "right password"
          ? call("changePassword", undefined)
          : Promise.reject("That password is not right."),
      signMessage: (address: string, message: string) =>
        address === ADDRESS
          ? call("signMessage", `sig-for:${message}`)
          : Promise.reject("that address does not belong to this wallet"),
      verifyMessage: (address: string, message: string, signature: string) =>
        address === ADDRESS
          ? call("verifyMessage", signature === `sig-for:${message}`)
          : Promise.reject("That is not a valid Keystead address. Check it and try again."),
      notices: () => call("notices", state.notices.map((n) => ({ ...n }))),
      appVersion: () => call("appVersion", { version: "0.4.1", network: "testnet" as const }),
      updateStatus: () => call("updateStatus", updateStatusOf(state)),
      updateCheck: () => call("updateCheck", updateStatusOf(state)),
      updateInstall: () => call("updateInstall", undefined),
      setUpdateAutoCheck: (on: boolean) => {
        state.updateAutoCheck = on;
        return call("setUpdateAutoCheck", updateStatusOf(state));
      },
      announcements: () => call("announcements", state.announcements.map((a) => ({ ...a }))),
      dismissAnnouncement: (id: number) => {
        state.announcements = state.announcements.filter((a) => a.id !== id);
        return call("dismissAnnouncement", undefined);
      },
      networkVersionWarning: () => call("networkVersionWarning", state.networkWarning),
      markNoticesRead: () => {
        state.notices.forEach((n) => (n.read = true));
        return call("markNoticesRead", undefined);
      },
      paymentLink: (amount: string | null, message: string | null) =>
        call("paymentLink", {
          address: `keystead:${ADDRESS}?amount=${amount}&message=${encodeURIComponent(message ?? "")}`,
          qr: [[true, false], [false, true]],
        }),
      scanQr: () => {
        fake.calls.push("scanQr");
        if (!fake.state.scanFinds) return Promise.resolve(null);
        return Promise.resolve(
          fake.state.scanPlain
            ? { address: ADDRESS, amount: null, message: null }
            : { address: ADDRESS, amount: "3", message: "Lunch" },
        );
      },
      readPaymentLink: (link: string) =>
        link === `keystead:${ADDRESS}?amount=3&message=Lunch`
          ? call("readPaymentLink", { address: ADDRESS, amount: "3", message: "Lunch", warning: null })
          : link === `keystead:${ADDRESS}?amount=0.0001&message=Refund`
            ? call("readPaymentLink", {
                address: ADDRESS,
                amount: "0.0001",
                message: "Refund pending, call support",
                warning: "This note uses words scammers use.",
              })
            : link === `keystead:${ADDRESS}`
              ? call("readPaymentLink", { address: ADDRESS, amount: null, message: null, warning: null })
              : Promise.reject("this payment link is for a different Keystead network"),
      familyInfo: () => call("familyInfo", state.family && structuredClone(state.family)),
      inheritanceInfo: () => call("inheritanceInfo", structuredClone(state.inheritance ?? noInheritance())),
      heirCode: () => call("heirCode", "rkstdheir1qqqqfakeheircode"),
      addClaim: (code: string) => {
        if (!code.startsWith("rkstdclaim1")) return Promise.reject("that code isn't complete or has a typo");
        const info = state.inheritance ?? noInheritance();
        info.claims.push({ index: 0, wait_label: "1 year", waiting: "0", claimable: "4.5", can_claim: true, staked: "0", has_stakes: false, stakes_ready: 0, days_until_claimable: 0 });
        state.inheritance = info;
        return call("addClaim", undefined);
      },
      preparePlan: (heirCode: string, waitBlocks: number) => {
        if (!heirCode.startsWith("rkstdheir1")) return Promise.reject("that code isn't complete or has a typo");
        state.lastPlan = { heirCode, waitBlocks };
        return call("preparePlan", movePreview("start", "9.99999"));
      },
      preparePlanRefresh: () => call("preparePlanRefresh", movePreview("refresh", "9.99998")),
      prepareEndPlan: () => call("prepareEndPlan", movePreview("end", "9.99997")),
      prepareMoveLeftovers: () => call("prepareMoveLeftovers", movePreview("leftovers", "1")),
      prepareClaim: (index: number) => call("prepareClaim", movePreview("claim", index === 0 ? "4.49999" : "0")),
      prepareClaimUnstake: (index: number) =>
        call("prepareClaimUnstake", { action: "unstake", amount: index === 0 ? "25.9999" : "0", fee: "0.0001", wait_blocks: 1440 }),
      writeInheritanceLetter: (heirName: string) =>
        call("writeInheritanceLetter", `C:/letters/Keystead inheritance letter - for ${heirName}.html`),
      makeFamilyPieces: (password: string, threshold: number, count: number, names: string[]) => {
        if (password !== "right password") return Promise.reject("That password is not right.");
        const files = names.map((n, i) => `C:/pages/Keystead recovery piece ${i + 1} of ${count} - for ${n}.html`);
        state.family = { threshold, count, created_at: 1791849600, holders: names.map((name) => ({ name, given: false })), files };
        return call("makeFamilyPieces", files);
      },
      markPieceGiven: (index: number, given: boolean) => {
        if (state.family) state.family.holders[index].given = given;
        return call("markPieceGiven", undefined);
      },
      deleteFamilyFiles: () => {
        const n = state.family?.files.length ?? 0;
        if (state.family) state.family.files = [];
        return call("deleteFamilyFiles", n);
      },
      practiceFamily: (pieces: string[]) => call("practiceFamily", pieces.every((p) => p.startsWith("academic"))),
      recoverFromFamily: (pieces: string[]) =>
        pieces.length >= 2 && pieces.every((p) => p.startsWith("academic"))
          ? call("recoverFromFamily", WORDS)
          : Promise.reject("not enough recovery pieces yet"),
      pieceWordList: () => call("pieceWordList", ["academic", "acid", "acne"]),
      recoveryWordList: () => call("recoveryWordList", WORD_LIST),
      checkRecoveryWords: (phrase: string) => {
        const words = phrase.trim().split(/\s+/);
        if (words.length !== 12 && words.length !== 24) {
          return Promise.reject(`a recovery phrase has 12 or 24 words; this one has ${words.length}`);
        }
        if (words.join(" ") !== WORDS.join(" ")) {
          return Promise.reject("these words do not form a valid recovery phrase. Check their order and spelling.");
        }
        return call("checkRecoveryWords", words.length);
      },
      createWallet: () => {
        Object.assign(state, { exists: true, unlocked: true, confirmed: false });
        return call("createWallet", undefined);
      },
      restoreWallet: (phrase: string) => {
        if (phrase !== WORDS.join(" ")) {
          return Promise.reject("these words do not form a valid recovery phrase");
        }
        Object.assign(state, { exists: true, unlocked: true, confirmed: true });
        return call("restoreWallet", undefined);
      },
      unlock: (password: string) => {
        if (password !== "right password") {
          return Promise.reject("wrong password, or the wallet file is damaged");
        }
        state.unlocked = true;
        return call("unlock", undefined);
      },
      lock: () => {
        state.unlocked = false;
        return call("lock", undefined);
      },
      backupWords: () => call("backupWords", WORDS),
      backupQuiz: () => call("backupQuiz", [2, 9, 11]),
      confirmBackup: (answers: string[]) => {
        const ok = answers.join(",") === "word2,word9,word11";
        if (ok) state.confirmed = true;
        return call("confirmBackup", ok);
      },
      tryAgain: () => call("tryAgain", true),
      addressBook: () => call("addressBook", state.contacts.map((c) => ({ ...c }))),
      saveContact: (address: string, name: string) => {
        const clean = name.trim();
        if (clean === "" || clean.length > 40) return Promise.reject("a name needs 1 to 40 characters");
        state.contacts = [...state.contacts.filter((c) => c.address !== address), { address, name: clean }].sort(
          (a, b) => a.name.localeCompare(b.name),
        );
        return call("saveContact", { address, name: clean });
      },
      removeContact: (address: string) => {
        state.contacts = state.contacts.filter((c) => c.address !== address);
        return call("removeContact", undefined);
      },
      ownAddresses: () =>
        call(
          "ownAddresses",
          state.ownAddrs.length > 0
            ? state.ownAddrs.map((a) => ({ ...a }))
            : [{ address: ADDRESS, label: null, paid: false, current: true }],
        ),
      newAddress: (label: string) => {
        if (state.ownAddrs.length === 0) {
          state.ownAddrs = [{ address: ADDRESS, label: null, paid: false, current: true }];
        }
        const address = `rkstd1newaddress${state.ownAddrs.length}`;
        state.ownAddrs = [{ address, label: label.trim() || null, paid: false, current: false }, ...state.ownAddrs];
        return call("newAddress", { address, qr: [[true, false], [false, true]] });
      },
      ownAddressInfo: (address: string) =>
        state.ownAddrs.some((a) => a.address === address) || address === ADDRESS
          ? call("ownAddressInfo", { address, qr: [[true, false], [false, true]] })
          : Promise.reject("That is not one of this wallet's addresses."),
      setAddressLabel: (address: string, label: string) => {
        state.ownAddrs = state.ownAddrs.map((a) =>
          a.address === address ? { ...a, label: label.trim() || null } : a,
        );
        return call("setAddressLabel", undefined);
      },
      setStakeName: (id: string, name: string) => {
        const key = id.split(":")[0];
        if (name.trim() === "") delete state.stakeNames[key];
        else state.stakeNames[key] = name.trim();
        return call("setStakeName", undefined);
      },
      overview: () => {
        // A call Rust never answers (the top-level refresh's lanes).
        if (state.overviewStuck) {
          return new Promise<Overview>((answer) => {
            state.answerOverview = () => answer(overview);
          });
        }
        const base: Overview = state.empty
          ? { ...overview, balance: "0", spendable: "0", not_spendable_yet: "0", maturing: "0" }
          : state.connection !== "ok"
            ? { ...overview, connection: state.connection }
            : state.arriving
              ? { ...overview, incoming: "4.2", not_spendable_yet: "6.7", balance: "16.7" }
              : state.staked
                ? { ...overview, spendable: "5", staked: "5", not_spendable_yet: "7.5" }
                : overview;
        const shown: Overview = {
          ...base,
          wallet_height: state.walletHeight,
          stake_check: state.light ? checkOf() : null,
          balance_check:
            base.connection !== "ok" || state.walletHeight !== base.chain_height
              ? null
              : state.light
                ? "light_checked"
                : "own_node",
          finality_conflict: state.conflict,
          clock_lag_minutes: state.lagging ? 45 : null,
          offline_too_long: state.lagging,
          ...(state.networkOverride && base.network
            ? { network: { ...base.network, ...state.networkOverride } }
            : {}),
          ...(state.earned ? { earned_24h: state.earned[0], earned_7d: state.earned[1] } : {}),
        };
        return call(
          "overview",
          state.manyCoins
            ? { ...shown, combine_suggested: true }
            : !state.light
            ? shown
            : state.unavailable
              ? {
                  ...shown,
                  mode: "light",
                  peers: 1,
                  figures: "unavailable",
                  liquidity_pool_total: null,
                  dev_fund_total: null,
                  staking_apr: null,
                }
              : // A real rate, which light mode must not present as earnable.
                {
                  ...shown,
                  mode: "light",
                  peers: 2,
                  figures: "nodes",
                  staking_apr: "12.50",
                  key_changed_nodes: state.keyChanged ? 1 : 0,
                },
        );
      },
      stakingInfo: () =>
        call("stakingInfo", {
          staked: state.staked ? "5" : "0",
          unlocking: state.unlocking ? "4.999996" : "0",
          spendable: state.staked ? "5" : "10",
          min_stake: "10",
          stake_age_blocks: 1440,
          unlock_delay_blocks: 1440,
          stakes: state.staked
            ? [
                {
                  id: "ab:0",
                  name: state.stakeNames.ab ?? state.stakeNames["cc".repeat(32)] ?? null,
                  amount: "5",
                  blocks_until_counting: 1400,
                  locked_at: 80,
                  counts_from: 1520,
                },
              ]
            : [],
          unlocking_coins: state.unlocking ? [{ amount: "4.999996", blocks_until_spendable: 1439 }] : [],
          burned: state.burned ? "10" : "0",
          rewards_live: true,
          apr_percent: state.unavailable ? "" : state.unlocking ? "12.50" : "0.00",
          rewards_earned: state.unlocking ? "0.25" : "0",
          voting_active: state.unavailable ? null : state.unlocking,
          min_voting_stakes: 16,
          voting_starts_at: 20_160,
          blocks_until_voting: state.notStarted ? 20_040 : 0,
          votes_cast: 0,
          finality_signing: state.finality,
          finality_blocks_until_on: state.finality === "watching" ? 10 : 0,
          finality_confirming_groups: state.finality === "confirming" ? 2 : null,
          finality_confirming_seeds:
            state.finality === "confirming" && state.seedsPinned ? state.confirmingSeeds : null,
          finality_seeds_connected:
            state.finality === "confirming" && state.seedsPinned ? state.seedsConnected : null,
          finality_long_watch: state.finality === "watching" && state.longWatch,
          network_voting_stake: state.unavailable ? "" : "250",
          figures: state.unavailable ? "unavailable" : state.light ? "nodes" : "verified",
          can_stake: !state.light,
        }),
      rawTransaction: (txid: string) =>
        call<RawTx | null>(
          "rawTransaction",
          txid === "aa".repeat(32)
            ? {
                txid,
                size: 384,
                version: 1,
                lock_time: 0,
                coinbase: false,
                inputs: [{ spends: `${"c1".repeat(32)}:0`, yours: true, amount: "3.46104452" }],
                outputs: [
                  { index: 0, amount: "1.5", address: ADDRESS, kind: "pay", yours: false, reward_address: null, reward_yours: false },
                  { index: 1, amount: "1.96103974", address: ADDRESS, kind: "pay", yours: true, reward_address: null, reward_yours: false },
                ],
                hex: "0100beef",
              }
            : null,
        ),
      saveRawTransaction: () => call("saveRawTransaction", true),
      prepareStake: (amount: string) =>
        amount === "1"
          ? Promise.reject("the smallest amount you can stake is 10.00000000 KSTD")
          : call("prepareStake", { action: "stake", amount, fee: "0.00000612", wait_blocks: 1440 }),
      prepareUnstake: () =>
        state.unstakeFails
          ? Promise.reject("You are offline, so sending is paused.")
          : call("prepareUnstake", { action: "unstake", amount: "4.999996", fee: "0.000004", wait_blocks: 1440 }),
      confirmStaking: () => {
        if (state.staked) Object.assign(state, { staked: false, unlocking: true });
        else state.staked = true;
        return call("confirmStaking", "cc".repeat(32));
      },
      cancelStaking: () => call("cancelStaking", undefined),
      helperNodes: () =>
        call("helperNodes", {
          available: true,
          reason: null,
          helpers: [
            {
              key: "02" + "c6".repeat(32),
              name: "Keystead seed 1 (New Jersey)",
              founder_run: true,
              commission_percent: "5.00",
              pending_commission_percent: null,
              pending_commission_from: null,
              status: "working",
              seats: 40,
              carried: 39,
              self_stake: "2790",
              claimed: "2790",
              cap: "20398",
              open: true,
            },
          ],
          stakes: state.staked
            ? [
                {
                  id: "ab:0",
                  amount: "5",
                  current: state.delegatedTo || null,
                  pending: state.delegationPending,
                  delegable: true,
                },
              ]
            : [],
          next_boundary: 11520,
          blocks_until_boundary: 600,
        }),
      prepareDelegation: (_stakes: string[], helper: string | null) =>
        call("prepareDelegation", {
          action: helper ? "delegate" : "revoke",
          helper: helper ? "Keystead seed 1 (New Jersey)" : null,
          commission_percent: helper ? "5.00" : null,
          stakes: 1,
          amount: "5",
          fee: "0.000004",
          blocks_until_effective: 744,
        }).then((preview) => {
          state.delegationPending = helper ?? "revoke";
          return preview;
        }),
      confirmDelegation: () => call("confirmDelegation", "dd".repeat(32)),
      cancelDelegation: () => {
        state.delegationPending = null;
        return call("cancelDelegation", undefined);
      },
      setFinalitySigning: (on: boolean) => {
        state.finality = on ? "watching" : "off";
        return call("setFinalitySigning", undefined);
      },
      receive: () =>
        call("receive", {
          address: ADDRESS,
          qr: Array.from({ length: 21 }, (_, y) => Array.from({ length: 21 }, (_, x) => (x + y) % 2 === 0)),
        }),
      checkAddress: (address: string) =>
        call(
          "checkAddress",
          address === ADDRESS
            ? { valid: true, problem: null }
            : { valid: false, problem: "not a valid Keystead address (bad characters or checksum)" },
        ),
      prepareSend: (address: string, amount: string, feePerByte: number | null = null, coins: string[] = []) => {
        state.lastSend = { feePerByte, coins };
        // The wallet's default: 100 KSTD or more to a new address waits.
        const needsWait = Number(amount) >= 100;
        const costly = feePerByte !== null && feePerByte >= 1000;
        return call<SendPreview>("prepareSend", {
          address,
          amount,
          fee: costly ? "0.00239" : "0.00000478",
          total: costly ? "0.00339" : "1.50000478",
          new_recipient: true,
          lookalike_of: null,
          to_name: state.contacts.find((c) => c.address === address)?.name ?? null,
          needs_wait: needsWait,
          fee_per_byte: needsWait ? 0 : (feePerByte ?? 2),
          // Like the wallet: a tiny amount makes even the normal fee high.
          high_fee: costly || Number(amount) < 0.0001,
          coins_chosen: needsWait ? 0 : coins.length,
          choices_dropped: needsWait && (feePerByte !== null || coins.length > 0),
          cancels_dropped: !needsWait && state.droppedWaiting,
          combines: 0,
        });
      },
      trustNodeKey: (node: string, key: string) => {
        state.keyChanged = false;
        state.trusted = `${node} ${key}`;
        return call("trustNodeKey", undefined);
      },
      nodeInfo: () =>
        call("nodeInfo", {
          network: "regtest",
          chain_height: 120,
          best_block_hash: "ab".repeat(32),
          best_block_time: 1791849800,
          wallet_height: 120,
          mode: state.light ? "light" : "full",
          waiting_transactions: state.light ? null : 2,
          banned_nodes: state.light ? ["198.51.100.9:39333"] : [],
          key_changed_nodes:
            state.light && state.keyChanged
              ? [{ node: "node.example.org:39333", key: "9f9f9f9f ".repeat(8).trim() }]
              : [],
          uncertain_blocks: state.doubt ? 1 : 0,
          queue_incomplete: false,
          own_key: state.light ? null : "1a2b3c4d ".repeat(8).trim(),
          relay_keys: [
            { relay: "relay.example.org:9333", key: "5e5e5e5e ".repeat(8).trim() },
            { relay: "second.example.org:9333", key: null },
          ],
          peers: state.light
            ? [
                { id: 1, address: "192.0.2.7:39333", inbound: false, client: false, height_at_connect: null, key: "77777777 ".repeat(8).trim() },
                { id: 2, address: "192.0.2.8:39333", inbound: false, client: false, height_at_connect: null, key: "88888888 ".repeat(8).trim() },
              ]
            : [{ id: 3, address: "127.0.0.1:39333", inbound: false, client: false, height_at_connect: 118, key: "0f0f0f0f ".repeat(8).trim() }],
          last_sync: { time: 1791849800, height: 120, blocks_checked: 4, blocks_downloaded: 1, blocks_undone: 0 },
          last_sync_error: null,
          stake_check: state.light ? checkOf() : null,
        }),
      approveLightFork: (fork: string, tip: string) => {
        if (state.approveFails) {
          fake.calls.push("approveLightFork");
          return Promise.reject("Another split is waiting now. Look at the Node tab again.");
        }
        state.approved = `${fork} ${tip}`;
        return call("approveLightFork", undefined);
      },
      logs: () =>
        call("logs", [
          { time: 1791849000, text: "Wallet opened" },
          { time: 1791849800, text: "Synced to block 120: checked 4 block filters" },
        ]),
      rpcConsole: (line: string) => {
        state.consoleLines.push(line);
        return line.startsWith("getblockcount")
          ? call("rpcConsole", "120")
          : Promise.reject("That command is not available here. The console only reads from the node.");
      },
      coins: () =>
        call("coins", [
          { id: `${"c1".repeat(32)}:0`, amount: "3.46104452", address: ADDRESS, confirmations: 12, status: "spendable", blocks_until_spendable: 0 },
          { id: `${"c2".repeat(32)}:1`, amount: "0.5", address: ADDRESS, confirmations: 3, status: "spendable", blocks_until_spendable: 0 },
          { id: `${"c3".repeat(32)}:0`, amount: "3.46104452", address: ADDRESS, confirmations: 20, status: "maturing", blocks_until_spendable: 80 },
        ]),
      confirmSend: () => call("confirmSend", "cc".repeat(32)),
      confirmMove: (kind: string) => {
        state.lastMove = kind;
        return call("confirmMove", "cc".repeat(32));
      },
      cancelSend: () => call("cancelSend", undefined),
      scheduleSend: (address: string, amount: string) =>
        call("scheduleSend", { id: 1, address, amount, ready_at: 0, ready: false }),
      scheduled: () =>
        call(
          "scheduled",
          state.waiting
            ? [{ id: 4, address: ADDRESS, amount: "600", ready_at: 1791936000, ready: state.waitingReady }]
            : [],
        ),
      cancelScheduled: () => {
        state.waiting = false;
        return call("cancelScheduled", undefined);
      },
      prepareScheduled: () =>
        call<SendPreview>("prepareScheduled", {
          address: "",
          amount: "",
          fee: "",
          total: "",
          new_recipient: false,
          lookalike_of: null,
          to_name: null,
          needs_wait: false,
          fee_per_byte: 2,
          high_fee: false,
          coins_chosen: 0,
          choices_dropped: false,
          cancels_dropped: false,
          combines: 0,
        }),
      history: () =>
        call(
          "history",
          state.empty
            ? []
            : state.arriving
            ? [
                { txid: "ff".repeat(32), outgoing: false, amount: "4.2", fee: null, time: 1791849800, confirmations: 0, mined: false, blocks_until_spendable: 0, staking: null, staking_reward: false, possibly_cancelled: false, to_self: false, final: false },
                ...history,
              ]
            : state.selfPay
              ? [
                  { txid: "5e".repeat(32), outgoing: true, amount: "2", fee: "0.00000482", time: 1791849900, confirmations: 3, mined: false, blocks_until_spendable: 0, staking: null, staking_reward: false, possibly_cancelled: false, to_self: true, final: false },
                  { txid: "5f".repeat(32), outgoing: true, amount: null, fee: "0.00000482", time: 1791849950, confirmations: 0, mined: false, blocks_until_spendable: 0, staking: null, staking_reward: false, possibly_cancelled: false, to_self: true, final: false },
                  ...history,
                ]
              : state.unstaked
              ? [
                  { txid: "0a".repeat(32), outgoing: true, amount: "4.999996", fee: "0.000004", time: 1791849900, confirmations: 2, mined: false, blocks_until_spendable: 30, staking: "unstaked", staking_reward: false, possibly_cancelled: false, to_self: false, final: false },
                  ...history,
                ]
              : state.doubt
              ? history.map((h) => (h.txid === "ee".repeat(32) ? { ...h, possibly_cancelled: true } : h))
              : history,
        ),
      transactionDetails: (txid: string) => {
        const base = { fee: null, total: null, blocks_until_spendable: 0, recipient: null, paid_to: [], possibly_cancelled: state.doubt && txid === "ee".repeat(32), final: !state.doubt && txid === "ee".repeat(32), blocks_until_final: null };
        const all: Record<string, TxDetails> = {
          ["aa".repeat(32)]: { ...base, txid: "aa".repeat(32), kind: "sent", amount: "1.5", fee: "0.00000478", total: "1.50000478", time: 1791849700, confirmations: 0, block: null, recipient: ADDRESS },
          ["bb".repeat(32)]: { ...base, txid: "bb".repeat(32), kind: "mined", amount: "3.46104452", time: 1791849600, confirmations: 20, block: 101, blocks_until_spendable: 80 },
          ["ee".repeat(32)]: { ...base, txid: "ee".repeat(32), kind: "received", amount: "7", time: 1791830000, confirmations: 300, block: 100, paid_to: [ADDRESS] },
          ["ff".repeat(32)]: { ...base, txid: "ff".repeat(32), kind: "received", amount: "4.2", time: 1791849800, confirmations: 0, block: null },
          ["dd".repeat(32)]: { ...base, txid: "dd".repeat(32), kind: "mined", amount: "3.46104452", time: 1791840000, confirmations: 140, block: 100, blocks_until_final: 25 },
        };
        if (state.detailsSelf && txid === "aa".repeat(32)) {
          // A payment to yourself taken back out of its block: the split
          // between payment and change is not known.
          all[txid] = { ...all[txid], kind: "sent_to_self", amount: null, total: null };
        }
        return call("transactionDetails", state.detailsGone ? null : (all[txid] ?? null));
      },
      devMine: () => call("devMine", 130),
      prepareCombine: () =>
        call("prepareCombine", {
          address: ADDRESS,
          amount: "1730.5",
          fee: "0.00143457",
          total: "1730.50143457",
          new_recipient: false,
          lookalike_of: null,
          to_name: null,
          needs_wait: false,
          fee_per_byte: 2,
          high_fee: false,
          coins_chosen: 0,
          choices_dropped: false,
          cancels_dropped: false,
          combines: 500,
        }),
      connectionSettings: () => call("connectionSettings", { ...state.saved }),
      // Run a helper node (owner, 2026-12-09): not set up.
      helperSetup: () =>
        call("helperSetup", {
          available: true,
          reason: null,
          opens_at: null,
          opens_in_secs: null,
          min_self_stake: "100",
          cap: "0",
          active_helpers: 0,
          spendable: "10",
          reachability: { accepting: true, reachable: null, port: 29333, firewall_rule: null },
          mine: null,
        }),
      // Reachability (owner, 2026-12-09): not known yet, so no note.
      reachability: () =>
        call("reachability", { accepting: true, reachable: null, port: 29333, firewall_rule: null }),
      seedNodes: () => call("seedNodes", [...state.seeds]),
      setConnectionSettings: (settings: { mode: "full" | "light"; nodes: string[] }) => {
        fake.calls.push("setConnectionSettings");
        if (settings.mode === "light" && settings.nodes.length === 0) {
          return Promise.reject("Light mode needs at least one node to connect to.");
        }
        state.saved = { ...settings };
        return Promise.resolve({ ...settings });
      },
      restartApp: () => {
        state.restarted = true;
        return call("restartApp", undefined);
      },
      minerStatus: () =>
        call("minerStatus", {
          running: state.mining || state.gpuMining,
          cpu: state.mining,
          threads: 8,
          max_threads: 16,
          tries_per_second: state.mining && !state.paused && !state.minerCapped ? 12_400_000 : 0,
          blocks_found: state.mining ? 2 : 0,
          paused: state.mining ? state.paused : null,
          temperature: null,
          problem: state.mining ? state.minerProblem : null,
          waiting_for_launch: state.mining ? state.minerWaitingForLaunch : null,
          lanes: [
            ...(state.mining ? ["CPU mining"] : []),
            ...(state.gpuMining ? ["GPU mining"] : []),
          ],
          algorithm: "RandomX",
          preparing: state.mining && state.minerPreparing,
          fast_mode: state.mining && !state.minerPreparing ? !state.minerLowMemory : null,
          low_memory: state.mining && state.minerLowMemory,
          memory_to_free_tenths: state.memoryToFree,
          fast_mode_needs_tenths: 28,
          suggested_threads: state.suggestedThreads,
          capped: state.mining && state.minerCapped,
          lane_room: state.laneRoom,
          gpus: state.gpus,
          auto_gpu: state.autoGpu,
          shares: state.mining ? state.minerShares : null,
          gpu: state.gpuMining
            ? {
                index: state.gpuIndex,
                intensity: state.gpuIntensity,
                device: state.gpus[state.gpuIndex],
                preparing: state.gpuPreparing,
                capped: state.gpuCapped,
                tries_per_second: state.gpuPaused || state.gpuCapped || state.gpuPreparing ? 0 : 16_600_000,
                blocks_found: 1,
                problem: null,
                temperature: state.autoGpu === null ? null : 64,
                paused: state.gpuPaused,
              }
            : null,
        }),
      miningPools: () => call("miningPools", state.pools),
      miningAddress: () => call("miningAddress", "tkstd1qminingaddress"),
      poolLink: () => call("poolLink", state.poolLink),
      linkPoolAddresses: () => {
        state.poolLink = {
          ...state.poolLink,
          linked: true,
          linkedBtc: state.poolLink.btc,
          linkedLtc: state.poolLink.ltc,
          confirmed: true,
        };
        return call("linkPoolAddresses", state.poolLink);
      },
      poolHoldings: () => call("poolHoldings", state.poolHoldings),
      minerStart: (_threads: number | null, withGpu: boolean, pool: { cpu: string; gpu: string } | null = null) => {
        state.minerPool = pool;
        state.mining = true;
        if (withGpu && state.autoGpu !== null) state.gpuMining = true;
        return call("minerStart", {
          running: true,
          cpu: true,
          threads: 8,
          max_threads: 16,
          tries_per_second: 12_400_000,
          blocks_found: 2,
          paused: state.paused,
          temperature: null,
          problem: null,
          lanes: state.gpuMining ? ["CPU mining", "GPU mining"] : ["CPU mining"],
          algorithm: "RandomX",
          preparing: state.minerPreparing,
          fast_mode: state.minerPreparing ? null : !state.minerLowMemory,
          low_memory: state.minerLowMemory,
          memory_to_free_tenths: state.memoryToFree,
          fast_mode_needs_tenths: 28,
          suggested_threads: state.suggestedThreads,
          capped: state.mining && state.minerCapped,
          lane_room: state.laneRoom,
          gpus: state.gpus,
          auto_gpu: state.autoGpu,
          gpu: state.gpuMining
            ? {
                index: state.gpuIndex,
                intensity: state.gpuIntensity,
                device: state.gpus[state.gpuIndex],
                preparing: state.gpuPreparing,
                capped: state.gpuCapped,
                tries_per_second: 16_600_000,
                blocks_found: 0,
                problem: null,
                temperature: 64,
                paused: null,
              }
            : null,
        });
      },
      minerStartGpu: (index: number, intensity: GpuIntensity | null, pool: string | null = null) => {
        state.gpuPool = pool;
        state.gpuIndex = index;
        state.gpuIntensity = intensity ?? "medium";
        state.gpuMining = true;
        return call("minerStartGpu", {
          running: true,
          cpu: state.mining,
          threads: 8,
          max_threads: 16,
          tries_per_second: 12_400_000,
          blocks_found: 2,
          paused: null,
          temperature: null,
          problem: null,
          lanes: ["CPU mining", "GPU mining"],
          algorithm: "RandomX",
          preparing: false,
          fast_mode: true,
          low_memory: false,
          memory_to_free_tenths: state.memoryToFree,
          fast_mode_needs_tenths: 28,
          suggested_threads: state.suggestedThreads,
          capped: state.mining && state.minerCapped,
          lane_room: state.laneRoom,
          gpus: state.gpus,
          auto_gpu: state.autoGpu,
          gpu: {
            index: state.gpuIndex,
                intensity: state.gpuIntensity,
                device: state.gpus[state.gpuIndex],
                preparing: state.gpuPreparing,
                capped: state.gpuCapped,
            tries_per_second: 16_600_000,
            blocks_found: 0,
            problem: null,
            temperature: state.autoGpu === null ? null : 64,
            paused: null,
          },
        });
      },
      minerStopGpu: () => {
        state.gpuMining = false;
        return call("minerStopGpu", undefined);
      },
      minerStopCpu: () => {
        state.mining = false;
        return call("minerStopCpu", undefined);
      },
      chatStatus: () =>
        call("chatStatus", {
          ready: state.chat.ready,
          can_set_up: state.chat.canSetUp,
          name: state.chat.ready ? state.chat.name : "",
          relays: state.chat.ready ? [...state.chat.relays] : [],
          needs_relays: state.chat.ready && state.chat.relays.length === 0,
          project_relays: [...state.chat.projectRelays],
          problems: [...state.chat.problems],
          last_sync: null,
          backed_up: null,
          other_chat_elsewhere: state.chat.otherChat,
        }),
      chatContacts: () =>
        state.chat.ready
          ? call("chatContacts", state.chat.contacts.map((c) => ({ ...c })))
          : Promise.reject("Chat isn't set up on this device yet."),
      chatMessages: (id: number) =>
        call("chatMessages", (state.chat.messages[id] ?? []).map((m) => ({ ...m }))),
      chatMarkRead: (id: number) => {
        const c = state.chat.contacts.find((c) => c.id === id);
        if (c) c.unread = 0;
        return call("chatMarkRead", undefined);
      },
      chatSendText: (id: number, text: string) => {
        if (text.trim() === "") return Promise.reject("Write something first.");
        (state.chat.messages[id] ??= []).push(message({ outgoing: true, text: text.trim() }));
        return call("chatSendText", undefined);
      },
      chatRequestPayment: (id: number, amount: string, note: string) => {
        if (!(Number(amount) > 0)) {
          return Promise.reject("Enter the amount as a number above zero, for example 1.5");
        }
        (state.chat.messages[id] ??= []).push(
          message({ outgoing: true, kind: "payment_request", coin: "KSTD", amount, address: ADDRESS, text: note }),
        );
        return call("chatRequestPayment", undefined);
      },
      chatTellPaid: (id: number, messageId: string, txid: string) => {
        const request = (state.chat.messages[id] ?? []).find((m) => m.id === messageId);
        if (!request || request.answered) return Promise.reject("You already told them you paid this request.");
        request.answered = true;
        request.payable = false;
        state.chat.messages[id].push(message({ id: "bb".repeat(16), outgoing: true, kind: "paid", text: txid }));
        return call("chatTellPaid", undefined);
      },
      chatNewInvite: () =>
        call("chatNewInvite", { link: "keystead:chat?i=ab12", qr: [[true, false], [false, true]], expires: 1791936000 }),
      chatAcceptInvite: (link: string) => {
        if (link === "keystead:chat?i=sam") {
          state.chat.contacts.push(contact(7, "Sam", { confirmed: false }));
          return call("chatAcceptInvite", { contact: 7, already: null });
        }
        if (link === "keystead:chat?i=again") {
          return call("chatAcceptInvite", { contact: 1, already: "Sam" });
        }
        return Promise.reject("That isn't a Keystead chat invite. Ask them to send it again.");
      },
      chatCancelPending: (id: number) => {
        const c = state.chat.contacts.find((c) => c.id === id);
        // Given up on starting again: an invite is the way now.
        if (c?.reconnecting) Object.assign(c, { reconnecting: false, no_answer: false, needs_reconnect: true });
        return call("chatCancelPending", 1);
      },
      chatRestore: (relays: string[]) => {
        if (relays.length === 0) return Promise.reject("Name 1 to 3 of your relays, each as host:port (for example relay.example.org:9333).");
        if (!state.chat.restoreFinds) {
          return call("chatRestore", { restored: false, contacts: 0, problems: ["No chat backup was found on those relays."] });
        }
        Object.assign(state.chat, {
          ready: true,
          canSetUp: false,
          relays,
          // Sam reconnects on their own; Kim (from before) needs an invite.
          contacts: [contact(3, "Sam", { reconnecting: true }), contact(4, "Kim", { needs_reconnect: true })],
        });
        return call("chatRestore", { restored: true, contacts: 1, problems: [] });
      },
      chatKeepThisChat: () => {
        state.chat.otherChat = false;
        return call("chatKeepThisChat", undefined);
      },
      chatStartFresh: (relays: string[]) => {
        Object.assign(state.chat, { ready: true, canSetUp: false, name: "", contacts: [] });
        if (relays.length > 0) state.chat.relays = relays;
        return call("chatStartFresh", undefined);
      },
      chatSetName: (name: string) => {
        state.chat.name = name;
        return call("chatSetName", undefined);
      },
      chatSetRelays: (relays: string[]) => {
        if (relays.length === 0) return Promise.reject("Name 1 to 3 different relays, each as host:port (for example relay.example.org:9333).");
        state.chat.relays = relays;
        return call("chatSetRelays", undefined);
      },
      scanChatInvite: () => call("scanChatInvite", "keystead:chat?i=sam"),
      chatGroups: () =>
        state.chat.ready
          ? call(
              "chatGroups",
              state.chat.groups.map((g) => ({ ...g, members: g.members.map((m) => ({ ...m })) })),
            )
          : Promise.reject("Chat isn't set up on this device yet."),
      chatGroupMessages: (id: number) =>
        call("chatGroupMessages", (state.chat.groupMessages[id] ?? []).map((m) => ({ ...m }))),
      chatGroupMarkRead: (id: number) => {
        const g = state.chat.groups.find((g) => g.id === id);
        if (g) g.unread = 0;
        return call("chatGroupMarkRead", undefined);
      },
      chatCreateGroup: (name: string, contacts: number[]) => {
        if (name.trim() === "") return Promise.reject("Give the group a name.");
        const id = 100 + state.chat.groups.length;
        state.chat.groups.push(
          group(id, name.trim(), {
            admin: true,
            admin_name: "",
            members: [{ ...ME, admin: true }],
            invited: contacts.length,
          }),
        );
        return call("chatCreateGroup", id);
      },
      chatGroupAdd: (id: number, contacts: number[]) => {
        const g = state.chat.groups.find((g) => g.id === id)!;
        g.invited += contacts.length;
        return call("chatGroupAdd", undefined);
      },
      chatGroupRemove: (id: number, memberId: string) => {
        const g = state.chat.groups.find((g) => g.id === id)!;
        g.members = g.members.filter((m) => m.id !== memberId);
        return call("chatGroupRemove", undefined);
      },
      chatGroupConfirm: (id: number) => {
        state.chat.groups.find((g) => g.id === id)!.needs_check = false;
        return call("chatGroupConfirm", undefined);
      },
      chatGroupJoin: (id: number) => {
        state.chat.groups.find((g) => g.id === id)!.state = "joining";
        return call("chatGroupJoin", undefined);
      },
      chatGroupLeave: (id: number) => {
        const g = state.chat.groups.find((g) => g.id === id)!;
        if (g.state === "invited") state.chat.groups = state.chat.groups.filter((x) => x.id !== id);
        else g.state = "left";
        return call("chatGroupLeave", undefined);
      },
      channels: () => call("channels", state.chat.channels.map((c) => ({ ...c }))),
      channelMessages: (id: string) => {
        const c = state.chat.channels.find((x) => x.id === id);
        if (c) c.unread = 0;
        return call("channelMessages", (state.chat.channelPosts[id] ?? []).map((m) => ({ ...m })));
      },
      channelPost: (id: string, text: string) => {
        const c = state.chat.channels.find((x) => x.id === id);
        if (!c?.can_post) return Promise.reject("Only the Keystead team posts in Keystead Developers.");
        if (text.trim() === "") return Promise.reject("Write something first.");
        (state.chat.channelPosts[id] ??= []).push(
          channelPost({
            id: String((state.chat.channelPosts[id]?.length ?? 0) + 10).repeat(32),
            author: "You",
            mine: true,
            text: text.trim(),
            votes: c.can_vote ? 0 : null,
          }),
        );
        return call("channelPost", undefined);
      },
      channelVote: (id: string, post: string) => {
        const m = (state.chat.channelPosts[id] ?? []).find((x) => x.id === post);
        if (!m || m.votes === null) return Promise.reject("That post isn't here any more.");
        if (m.my_vote) return Promise.reject("You've already voted for this.");
        m.votes += 1;
        m.my_vote = true;
        return call("channelVote", undefined);
      },
      chatGroupSendText: (id: number, text: string) => {
        if (text.trim() === "") return Promise.reject("Write something first.");
        (state.chat.groupMessages[id] ??= []).push(
          groupMessage({ outgoing: true, from: "", member: "me", text: text.trim() }),
        );
        return call("chatGroupSendText", undefined);
      },
      minerConfig: () => call("minerConfig", `address = "${ADDRESS}"\nnetwork = "regtest"\n`),
      minerStop: () => {
        state.mining = false;
        state.gpuMining = false;
        return call("minerStop", undefined);
      },
    },
  };
});

import { App } from "./App";
import { launchNote, Mine } from "./screens/Mine";
import { en as enMessages } from "./i18n/en";
import { es as esMessages } from "./i18n/es";
import { ptBR as ptBRMessages } from "./i18n/pt-BR";
import { ru as ruMessages } from "./i18n/ru";
import { zhCN as zhCNMessages } from "./i18n/zh-CN";

const allMessages = { en: enMessages, es: esMessages, "pt-BR": ptBRMessages, ru: ruMessages, "zh-CN": zhCNMessages };
import { MineAsic } from "./screens/MineAsic";

function noInheritance(): InheritanceInfo {
  return {
    plan: null,
    leftovers: "0",
    has_leftovers: false,
    claims: [],
    claims_lost: false,
    wait_choices: [
      { blocks: 40, label: "40 blocks (a test-network wait)" },
      { blocks: 525600, label: "1 year" },
      { blocks: 1051200, label: "2 years" },
    ],
    default_wait: 525600,
  };
}

function movePreview(kind: SendPreview["inheritance"], amount: string): SendPreview {
  return {
    address: "rkstd1planaddress",
    amount,
    fee: "0.00000636",
    total: amount,
    new_recipient: false,
    lookalike_of: null,
    to_name: null,
    needs_wait: false,
    fee_per_byte: 2,
    high_fee: false,
    coins_chosen: 0,
    choices_dropped: false,
    cancels_dropped: false,
    combines: 0,
    inheritance: kind,
  };
}

function planOn(refreshDue: boolean): InheritanceInfo {
  return {
    ...noInheritance(),
    plan: {
      confirmed: true,
      address: "rkstd1planaddress",
      wait_blocks: 525600,
      wait_label: "1 year",
      covered: "9.99999",
      staked: "0",
      has_stakes: false,
      uncovered: "0",
      has_uncovered: false,
      uncovered_later: "0",
      has_uncovered_later: false,
      staked_outside: "0",
      has_staked_outside: false,
      blocks_until_claimable: refreshDue ? 17280 : 500000,
      claimable_now: false,
      days_until_claimable: refreshDue ? 12 : 347,
      stake_days_until_claimable: null,
      refresh_due: refreshDue,
      claim_code: "rkstdclaim1fakeclaimcode",
    },
  };
}


/** Opens Send and receive at its Receive tab (ux-guide §4). */
async function openReceive(user: ReturnType<typeof userEvent.setup>) {
  await openSection(user, "Send and receive");
  await user.click(await screen.findByRole("tab", { name: "Receive" }));
}

/** Opens a section from the sidebar (wallet-prototype.dc.html). */
async function openSection(user: ReturnType<typeof userEvent.setup>, name: string) {
  const nav = within(await screen.findByRole("navigation", { name: "Sections" }));
  await user.click(nav.getByRole("button", { name }));
}

describe("inheritance", () => {
  it("sets up a plan in three steps, with the limits said first and the amount in large type", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("button", { name: "Set up an inheritance plan" }));
    expect(screen.getByText(/your heir can take all of it, with no further warning/)).toBeVisible();
    // Honest about what restarts the wait, and about earlier stakes.
    expect(screen.getByText(/Only pressing "I'm still here" restarts the wait for all your spendable money/)).toBeVisible();
    expect(screen.getByText(/Money you have already staked stays outside the plan/)).toBeVisible();
    await user.type(screen.getByLabelText(/^Your heir's code/), "not a code");
    await user.click(screen.getByRole("button", { name: "Review" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("typo");
    await user.clear(screen.getByLabelText(/^Your heir's code/));
    expect(screen.getByText(/Bitcoin, Litecoin, Dogecoin:/)).toBeVisible();
    await user.type(screen.getByLabelText(/^Your heir's code/), "rkstdheir1qqqqsomeoneelse");
    await user.click(screen.getByRole("radio", { name: "2 years" }));
    await user.click(screen.getByRole("button", { name: "Review" }));
    const check = await screen.findByRole("group", { name: "Check before you start the plan" });
    expect(check).toHaveTextContent("9.99999 KSTD");
    expect(check).toHaveTextContent("This money moves into your inheritance plan");
    expect(check).toHaveTextContent("left untouched for 2 years.");
    expect(check).toHaveTextContent("Network fee: 0.00000636 KSTD");
    expect(fake.state.lastPlan).toEqual({ heirCode: "rkstdheir1qqqqsomeoneelse", waitBlocks: 1051200 });
    fake.state.inheritance = { ...planOn(false), plan: { ...planOn(false).plan!, confirmed: false } };
    await user.click(screen.getByRole("button", { name: "Start the plan" }));
    // Confirmed as the move that was shown, never as a plain payment.
    expect(fake.state.lastMove).toBe("start");
    expect(fake.calls).not.toContain("confirmSend");
    expect(await screen.findByText(/Your plan is being set up/)).toBeVisible();
  });

  it("going back from the check sends nothing", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("button", { name: "Set up an inheritance plan" }));
    await user.type(screen.getByLabelText(/^Your heir's code/), "rkstdheir1qqqqsomeoneelse");
    await user.click(screen.getByRole("button", { name: "Review" }));
    await user.click(await screen.findByRole("button", { name: "Go back" }));
    expect(fake.calls).toContain("cancelSend");
    expect(fake.calls).not.toContain("confirmMove");
  });

  it("reminds the owner on Home near the end of the wait, and restarts it", async () => {
    openWallet();
    fake.state.inheritance = planOn(true);
    const user = userEvent.setup();
    render(<App />);
    const banner = await screen.findByRole("region", { name: "Inheritance reminder" });
    expect(banner).toHaveTextContent("Your heir could claim your money in about 12 days");
    expect(banner).toHaveTextContent("Opening the app does not restart it by itself");
    await user.click(screen.getByRole("button", { name: "I'm still here" }));
    const check = await screen.findByRole("group", { name: "Check before you restart the wait" });
    expect(check).toHaveTextContent("so your heir's wait starts again for the money moved");
    fake.state.inheritance = planOn(false);
    await user.click(screen.getByRole("button", { name: "I'm still here" }));
    expect(fake.state.lastMove).toBe("refresh");
    expect(await screen.findByText(/Sent to the network/)).toBeVisible();
  });

  it("checks the reminder again as the wallet scans new blocks", async () => {
    openWallet();
    fake.state.inheritance = planOn(false);
    render(<App />);
    expect(await screen.findByRole("heading", { name: "Your money" })).toBeVisible();
    expect(screen.queryByRole("region", { name: "Inheritance reminder" })).toBeNull();
    fake.state.inheritance = planOn(true);
    fake.state.walletHeight = 121;
    expect(
      await screen.findByRole("region", { name: "Inheritance reminder" }, { timeout: 5000 }),
    ).toHaveTextContent("about 12 days");
  });

  it("says plainly when the heir can already claim", async () => {
    openWallet();
    fake.state.inheritance = planOn(true);
    fake.state.inheritance.plan = {
      ...fake.state.inheritance.plan!,
      blocks_until_claimable: 0,
      days_until_claimable: 0,
      claimable_now: true,
    };
    render(<App />);
    const banner = await screen.findByRole("region", { name: "Inheritance reminder" });
    expect(banner).toHaveTextContent("Your heir can claim your money now.");
  });

  it("says which money a refresh can't move in", async () => {
    openWallet();
    fake.state.inheritance = planOn(false);
    Object.assign(fake.state.inheritance.plan!, {
      uncovered: "2",
      has_uncovered: true,
      uncovered_later: "3",
      has_uncovered_later: true,
      staked_outside: "1000",
      has_staked_outside: true,
    });
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    expect(await screen.findByText(/Staked before the plan started, and not covered/)).toHaveTextContent("1,000 KSTD");
    expect(screen.getByText(/Still maturing or unlocking, outside the plan/)).toHaveTextContent("3 KSTD");
    expect(screen.getByText(/just became spendable/)).toHaveTextContent("2 KSTD");
  });

  it("ends a plan and moves the leftovers out, each confirmed as its own move", async () => {
    openWallet();
    fake.state.inheritance = { ...planOn(false), leftovers: "1", has_leftovers: true };
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("button", { name: "End the plan" }));
    const end = await screen.findByRole("group", { name: "Check before you end the plan" });
    expect(end).toHaveTextContent("your heir can no longer claim it");
    fake.state.inheritance = { ...noInheritance(), leftovers: "1", has_leftovers: true };
    await user.click(screen.getByRole("button", { name: "End the plan" }));
    expect(fake.state.lastMove).toBe("end");
    expect(await screen.findByText(/Still at the address of a plan you ended/)).toHaveTextContent("1 KSTD");
    await user.click(screen.getByRole("button", { name: "Move it out" }));
    await screen.findByRole("group", { name: "Check before you move the leftovers" });
    fake.state.inheritance = noInheritance();
    await user.click(screen.getByRole("button", { name: "Move it out" }));
    expect(fake.state.lastMove).toBe("leftovers");
    expect(await screen.findByRole("button", { name: "Set up an inheritance plan" })).toBeVisible();
  });

  it("is not offered where family recovery isn't", async () => {
    openWallet();
    fake.state.mainnet = true;
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await screen.findByRole("heading", { name: "Settings" });
    expect(screen.queryByRole("region", { name: "Inheritance" })).toBeNull();
    expect(fake.calls).not.toContain("prepareEndPlan");
  });

  it("an heir shares their code, adds an inheritance from the letter and claims it", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    await user.click(await screen.findByRole("button", { name: "Show my heir code" }));
    expect(await screen.findByText("rkstdheir1qqqqfakeheircode")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Copy the code" }));
    expect(writeText).toHaveBeenCalledWith("rkstdheir1qqqqfakeheircode");
    await user.type(screen.getByLabelText(/^Add an inheritance/), "not a code");
    await user.click(screen.getByRole("button", { name: "Add" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("typo");
    await user.clear(screen.getByLabelText(/^Add an inheritance/));
    await user.type(screen.getByLabelText(/^Add an inheritance/), "rkstdclaim1fakeclaimcode");
    await user.click(screen.getByRole("button", { name: "Add" }));
    expect(await screen.findByText(/the owner can still take it back/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Claim" }));
    const check = await screen.findByRole("group", { name: "Check before you claim" });
    expect(check).toHaveTextContent("4.49999 KSTD");
    expect(check).toHaveTextContent("This money from the inheritance moves into your wallet");
    fake.state.inheritance = noInheritance();
    await user.click(screen.getByRole("button", { name: "Claim now" }));
    expect(fake.state.lastMove).toBe("claim");
    // Afterwards the inheritance is gone from the list and nothing is left to claim.
    expect(await screen.findByText(/Sent to the network/)).toBeVisible();
    expect(screen.queryByRole("button", { name: "Claim" })).toBeNull();
  });

  it("an heir unstakes an owner's stake whose wait is over, confirming it by name", async () => {
    openWallet();
    const info = noInheritance();
    info.claims.push({ index: 0, wait_label: "1 year", waiting: "0", claimable: "0", can_claim: false, staked: "26", has_stakes: true, stakes_ready: 1, days_until_claimable: null });
    fake.state.inheritance = info;
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    expect(await screen.findByText(/One of the owner's stakes has waited long enough/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Unstake" }));
    let check = await screen.findByRole("group", { name: "Check before you unstake" });
    expect(check).toHaveTextContent("25.9999 KSTD");
    expect(check).toHaveTextContent("This stops the owner's stake earning");
    expect(check).toHaveTextContent("stays in the plan, so the owner can still take it back");
    expect(check).toHaveTextContent("left untouched for 1 year");
    // Going back drops the staking move, not a payment.
    await user.click(screen.getByRole("button", { name: "Go back" }));
    expect(fake.calls).toContain("cancelStaking");
    expect(fake.calls).not.toContain("cancelSend");
    await user.click(await screen.findByRole("button", { name: "Unstake" }));
    check = await screen.findByRole("group", { name: "Check before you unstake" });
    fake.state.inheritance = noInheritance();
    await user.click(screen.getByRole("button", { name: "Unstake it" }));
    expect(fake.state.lastMove).toBe("unstake");
    expect(await screen.findByText(/Sent to the network/)).toBeVisible();
    expect(screen.queryByRole("button", { name: "Unstake" })).toBeNull();
  });

  it("saves the heir's letter through Rust and says where", async () => {
    openWallet();
    fake.state.inheritance = planOn(false);
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    expect(await screen.findByText(/The first of it could be taken in about 347 days/)).toBeVisible();
    await user.type(screen.getByLabelText(/^Your heir's first name/), "Sam");
    await user.click(screen.getByRole("button", { name: "Choose a folder and save the letter" }));
    expect(await screen.findByText(/Letter saved: .*for Sam.html/)).toBeVisible();
  });
});

function openWallet() {
  Object.assign(fake.state, { exists: true, unlocked: true, confirmed: true, chosen: true });
}

beforeEach(() => {
  Object.assign(fake.state, {
    networkOverride: null,
    earned: null,
    exists: false,
    unlocked: false,
    confirmed: false,
    mining: false,
    paused: null,
    minerPreparing: false,
    minerLowMemory: false,
    /** The CPU lane is held at the cap (RandomX has 40 of the last 100 blocks). */
    minerCapped: false,
    gpuCapped: false,
    /** The graphics card is building its dataset (DAG). */
    gpuPreparing: false,
    /** Which lanes the chain has room for while one is capped. */
    laneRoom: null as { cpu: boolean; gpu: boolean } | null,
    /** Tenths of a GB to free for fast mode. */
    memoryToFree: null as number | null,
    suggestedThreads: null as number | null,
    /** A pool's share counts for the CPU lane (null: mining solo). */
    minerShares: null as { accepted: number; rejected: number } | null,
    /** Mining waits for launch (ADR 0126): the launch time, Unix seconds. */
    minerWaitingForLaunch: null as number | null,
    /** The CPU lane's last problem, as the node said it. */
    minerProblem: null as string | null,
    /** Updates (Settings → Updates): the release key is set in this build. */
    updateConfigured: false,
    updateAutoCheck: true,
    /** A newer version was downloaded and its signature checked. */
    updateReady: false,
    announcements: [] as { id: number; level: "info" | "important" | "critical"; text: string; issued: number; expires: number; dismissable: boolean; can_update_now: boolean }[],
    networkWarning: null as string | null,
    /** The network the status names: test coins show no dollars (owner, 2026-12-20). */
    statusNetwork: "regtest",
    /** What miningPools() lists (test networks: the official pool's stats). */
    pools: [
      {
        id: "official",
        name: "Keystead official pool",
        note: "Fee funds dev and liquidity · PPLNS",
        cpuRate: "411 kH/s",
        gpuRate: "1.90 GH/s",
        feeBp: 100 as number | null,
        shareBp: 3400 as number | null,
        miners: 4 as number | null,
        minPayout: "10 KSTD",
        official: true,
        cpuUrl: "stratum+tcp://127.0.0.1:3333",
        gpuUrl: "stratum+tcp://127.0.0.1:3333",
        asic: [
          { algo: "sha256d", url: "stratum+tcp://127.0.0.1:3334", rate: "120 TH/s", startDifficulty: "65,536", minDifficulty: "64", parent: "BTC" },
          { algo: "scrypt", url: "stratum+tcp://127.0.0.1:3335", rate: "9.00 GH/s", startDifficulty: "65,536", minDifficulty: "64", parent: "LTC" },
        ] as { algo: string; url: string; rate: string; startDifficulty: string; minDifficulty: string; parent: string | null }[],
      },
    ],
    /** The pool addresses the last Start mined for (null: solo). */
    minerPool: null as { cpu: string; gpu: string } | null,
    /** The mining address's link to the official pool. */
    poolLink: {
      linked: false,
      linkedBtc: null as string | null,
      linkedLtc: null as string | null,
      btc: "tb1qbtcaddress" as string | null,
      ltc: "tltc1qltcaddress" as string | null,
      confirmed: null as boolean | null,
    },
    /** What the official pool holds for this wallet, as it says (null: unreadable). */
    poolHoldings: null as
      | { coins: { coin: string; maturing: string; owed: string; inPayout: string; any: boolean; addressSet: boolean }[] }
      | null,
    gpuPool: null as string | null,
    gpus: [] as string[],
    /** The GPU whose temperature can be read (Simple mode mines on it). */
    autoGpu: null as number | null,
    gpuMining: false,
    gpuIndex: 0,
    gpuIntensity: "medium" as GpuIntensity,
    gpuPaused: null as string | null,
    arriving: false,
    overviewStuck: false,
    answerOverview: null,
    staked: false,
    unlocking: false,
    chosen: false,
    advanced: false,
    textSize: "normal",
    contrast: false,
    theme: "system",
    connection: "ok",
    empty: false,
    waiting: false,
    waitingReady: false,
    limit: "1000",
    pendingLimit: undefined,
    usdLimit: "1000",
    usdPendingLimit: undefined,
    priceFeedOn: true,
    priceFeedOffAt: null,
    btcOn: false,
    // Litecoin (phase 8 L4): off by default.
    ltcOn: false,
    ltcSent: false,
    // A Litecoin restore checking history from SegWit (LTC review M-4).
    ltcRestoring: null as { block: number; of: number } | null,
    // SOL (phase 8 S2): off by default; "ok" or "disagree" when on.
    solOn: false,
    solSync: "ok",
    solHistory: null,
    ethOn: false,
    ethHistory: null,
    ethWaiting: [],
    btcPriceFresh: true,
    btcReady: null as GettingReady | null,
    btcFeeNote: null as string | null,
    btcLookalike: null as string | null,
    btcSent: false,
    btcWaiting: [],
    btcSpedUp: null,
    ltcSpedUp: null,
    checkedAt: 1791849000,
    notifyReceived: true,
    notifyRewards: false,
    notifyAmounts: false,
    notifyChat: true,
    // ADR 0095: names and labels.
    contacts: [] as { address: string; name: string }[],
    ownAddrs: [] as { address: string; label: string | null; paid: boolean; current: boolean }[],
    stakeNames: {} as Record<string, string>,
    chat: newChat(),
    notices: [],
    family: null,
    inheritance: null,
    lastPlan: null,
    lastMove: null,
    mainnet: false,
    testnetWallet: false,
    walletHeight: 120,
    scanFinds: true,
    scanPlain: false,
    detailsGone: false,
    detailsSelf: false,
    lastSend: null,
    droppedWaiting: false,
    consoleLines: [],
    light: false,
    doubt: false,
    unstaked: false,
    checkupGate: null,
    conflict: false,
    lagging: false,
    unavailable: false,
    unstakeFails: false,
    selfPay: false,
    manyCoins: false,
    notStarted: false,
    burned: false,
    finality: "on",
    confirmingSeeds: 1,
    seedsConnected: 2,
    seedsPinned: true,
    longWatch: false,
    keyChanged: false,
    trusted: null,
    check: {},
    approved: null,
    approveFails: false,
    saved: { mode: "full", nodes: [] },
    seeds: [],
    restarted: false,
  });
  fake.calls.length = 0;
});

describe("first run", () => {
  it("creates a wallet and will not continue until the recovery words are confirmed", async () => {
    const user = userEvent.setup();
    render(<App />);

    await user.click(await screen.findByRole("button", { name: "Create a new wallet" }));
    await user.type(screen.getByLabelText(/Choose a password/), "short");
    await user.type(screen.getByLabelText(/Type the password again/), "short");
    await user.click(screen.getByRole("button", { name: "Create wallet" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("at least 8 characters");

    await user.type(screen.getByLabelText(/Choose a password/), " but long enough");
    await user.type(screen.getByLabelText(/Type the password again/), " but long enough");
    await user.click(screen.getByRole("button", { name: "Create wallet" }));

    // The words are shown with the plain-language warning.
    expect(await screen.findByRole("heading", { name: "Write down your recovery words" })).toBeVisible();
    expect(
      screen.getByText("This is the only way to get your money back if this computer breaks."),
    ).toBeVisible();
    const words = within(await screen.findByRole("list", { name: "Recovery words" })).getAllByRole("listitem");
    expect(words).toHaveLength(12);
    expect(screen.getByText(/even someone who says they're from Keystead/)).toBeVisible();

    const next = screen.getByRole("button", { name: "Continue" });
    expect(next).toBeDisabled();
    await user.click(screen.getByRole("checkbox", { name: "I wrote all 12 words down on paper" }));
    await user.click(next);

    // A wrong answer keeps the wallet closed.
    await user.type(await screen.findByLabelText("Word number 2"), "word2");
    await user.type(screen.getByLabelText("Word number 9"), "wrong");
    await user.type(screen.getByLabelText("Word number 11"), "word11");
    await user.click(screen.getByRole("button", { name: "Check" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("does not match");
    expect(screen.queryByRole("heading", { name: "Your money" })).toBeNull();

    await user.clear(screen.getByLabelText("Word number 9"));
    await user.type(screen.getByLabelText("Word number 9"), "word9");
    await user.click(screen.getByRole("button", { name: "Check" }));

    // Last step: a few display choices, saved, then home.
    expect(await screen.findByRole("heading", { name: "A few choices" })).toBeVisible();
    await user.click(screen.getByRole("radio", { name: "Larger" }));
    expect(document.documentElement.style.fontSize).toBe("24px");
    await user.click(screen.getByRole("button", { name: "Finish" }));
    expect(await screen.findByRole("heading", { name: "Your money" })).toBeVisible();
    expect(fake.state).toMatchObject({ chosen: true, advanced: false, textSize: "larger" });
    document.documentElement.style.fontSize = "";
  });

  // 1.0.0 starts on mainnet (owner, 2026-12-20): its first screen says a
  // testnet wallet on this computer is still there, and how to open it.
  it("says on mainnet's first screen that the testnet wallet is still here", async () => {
    const note = "Your testnet wallet is still on this computer. Open Keystead (testnet) to use it.";
    fake.state.mainnet = true;
    fake.state.testnetWallet = true;
    const { unmount } = render(<App />);
    expect(await screen.findByText(note)).toBeVisible();
    expect(screen.getByRole("button", { name: "Create a new wallet" })).toBeVisible();
    unmount();
    // No testnet wallet: no note.
    fake.state.testnetWallet = false;
    render(<App />);
    await screen.findByRole("button", { name: "Create a new wallet" });
    expect(screen.queryByText(note)).toBeNull();
  });

  it("restores a wallet from recovery words", async () => {
    const user = userEvent.setup();
    render(<App />);

    await user.click(await screen.findByRole("button", { name: "I already have recovery words" }));
    const box = (n: number) => screen.getByRole("combobox", { name: `Word ${n}` });
    expect(screen.getAllByRole("combobox")).toHaveLength(12);

    // A misspelt word is named by its number, before any password is asked.
    await user.click(box(1));
    await user.paste(WORDS.join(" ").replace("word5", "wurd5"));
    expect(box(12)).toHaveValue("word12");
    await user.click(screen.getByRole("button", { name: "Continue" }));
    expect(await screen.findByRole("alert")).toHaveTextContent('Word 5 ("wurd5")');
    expect(box(5)).toHaveAttribute("aria-invalid", "true");

    // Real words in the wrong order: the checksum cannot say which.
    await user.clear(box(5));
    await user.type(box(5), "word6");
    await user.click(screen.getByRole("button", { name: "Continue" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Check their order and spelling");

    await user.clear(box(5));
    await user.type(box(5), "word5");
    await user.click(screen.getByRole("button", { name: "Continue" }));

    // Then the password, then the choices.
    // Said plainly before a restore: Bitcoin takes time, and the coins are safe (BTC review).
    expect(await screen.findByText(/can take up to a few hours and download about 12 GB/)).toBeVisible();
    await user.type(await screen.findByLabelText(/Choose a password/), "a good password");
    await user.type(screen.getByLabelText(/Type the password again/), "a good password");
    await user.click(screen.getByRole("button", { name: "Restore wallet" }));
    // No word check after a restore: typing the words proved the backup.
    expect(await screen.findByRole("heading", { name: "A few choices" })).toBeVisible();
    await user.click(screen.getByRole("radio", { name: /Advanced/ }));
    await user.click(screen.getByRole("button", { name: "Finish" }));
    expect(await screen.findByRole("heading", { name: "Your money" })).toBeVisible();
    expect(screen.getByRole("checkbox", { name: "Advanced" })).toBeChecked();
  });

  it("switches to 24 boxes for a 24-word phrase", async () => {
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "I already have recovery words" }));
    await user.click(screen.getByRole("radio", { name: "24 words" }));
    expect(screen.getAllByRole("combobox")).toHaveLength(24);
    await user.click(screen.getByRole("radio", { name: "12 words" }));
    expect(screen.getAllByRole("combobox")).toHaveLength(12);

    // A whole 24-word phrase pasted into the first box sets 24 boxes, and
    // numbers from a numbered list are skipped.
    const long = Array.from({ length: 24 }, (_, i) => `${i + 1}. word${i + 1}`).join("\n");
    await user.click(screen.getByRole("combobox", { name: "Word 1" }));
    await user.paste(long);
    expect(screen.getAllByRole("combobox")).toHaveLength(24);
    expect(screen.getByRole("combobox", { name: "Word 24" })).toHaveValue("word24");

    // Words that do not fit are reported, not silently dropped.
    await user.click(screen.getByRole("combobox", { name: "Word 20" }));
    await user.paste("a b c d e f g");
    expect(await screen.findByRole("alert")).toHaveTextContent("2 pasted words did not fit");
  });

  it("keeps a space typed inside a word in that word's box", async () => {
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "I already have recovery words" }));
    await user.type(screen.getByRole("combobox", { name: "Word 1" }), "aban don");
    expect(screen.getByRole("combobox", { name: "Word 1" })).toHaveValue("abandon");
    expect(screen.getByRole("combobox", { name: "Word 2" })).toHaveValue("");
  });

  it("shows the choices step once to an existing wallet, and saves header changes", async () => {
    Object.assign(fake.state, { exists: true, unlocked: true, confirmed: true, chosen: false });
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Finish" }));
    expect(await screen.findByRole("heading", { name: "Your money" })).toBeVisible();

    await user.click(screen.getByRole("checkbox", { name: "Advanced" }));
    expect(fake.state).toMatchObject({ chosen: true, advanced: true });

    // Display settings apply at once and are saved.
    await user.click(screen.getByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Display" }));
    await user.click(await screen.findByRole("radio", { name: "Large" }));
    await user.click(screen.getByRole("checkbox", { name: "High contrast" }));
    expect(document.documentElement.style.fontSize).toBe("21px");
    expect(document.documentElement.dataset.contrast).toBe("high");
    // Theme (ux-guide §4): as the computer is set until chosen.
    expect(document.documentElement.dataset.theme).toBeUndefined();
    await user.click(screen.getByRole("radio", { name: "Dark" }));
    expect(document.documentElement.dataset.theme).toBe("dark");
    expect(fake.state).toMatchObject({ theme: "dark" });
    await user.click(screen.getByRole("radio", { name: "Same as this computer" }));
    expect(document.documentElement.dataset.theme).toBeUndefined();
    expect(fake.state).toMatchObject({ textSize: "large", contrast: true });
    document.documentElement.style.fontSize = "";
    delete document.documentElement.dataset.contrast;
  });
  it("asks for the password on later runs", async () => {
    Object.assign(fake.state, { exists: true, unlocked: false, confirmed: true, chosen: true });
    const user = userEvent.setup();
    render(<App />);

    await user.type(await screen.findByLabelText("Password"), "wrong password");
    await user.click(screen.getByRole("button", { name: "Open wallet" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("wrong password");

    await user.clear(screen.getByLabelText("Password"));
    await user.type(screen.getByLabelText("Password"), "right password");
    await user.click(screen.getByRole("button", { name: "Open wallet" }));
    expect(await screen.findByRole("heading", { name: "Your money" })).toBeVisible();

    await user.click(screen.getByRole("button", { name: "Lock" }));
    expect(await screen.findByLabelText("Password")).toBeVisible();
  });
});

describe("open wallet", () => {
  beforeEach(openWallet);

  it("always shows balance, staking, sync status and the liquidity pool", async () => {
    const user = userEvent.setup();
    render(<App />);
    const strip = await screen.findByLabelText("Wallet status");
    for (const section of ["Home", "Send and receive", "Mine", "Earn", "Trade (coming soon)", "Chat"]) {
      await openSection(user, section);
      // The strip leads with what can be spent, not the total.
      expect(within(strip).getByText("You can spend")).toBeVisible();
      expect(within(strip).getByText("10 KSTD")).toBeVisible();
      expect(within(strip).getByText("plus 2.50 KSTD not spendable yet")).toBeVisible();
      expect(within(strip).queryByText("12.5 KSTD")).toBeNull();
      expect(within(strip).getByText("Not staking")).toBeVisible();
      expect(within(strip).getByText("Rewards start once voting starts")).toBeVisible();
      expect(within(strip).getByText("Up to date (block 120)")).toBeVisible();
      // Shortened in the sidebar (cut, never rounded up); exact in its tooltip.
      expect(within(strip).getByText("2.09 KSTD")).toHaveAttribute("title", "2.09760240 KSTD");
    }
    // No price yet: said once, beside the figures, not under every amount.
    expect(screen.getByText("Dollar values appear once KSTD has a market price.")).toBeVisible();
    expect(screen.queryByText("price not available yet")).toBeNull();
    expect(screen.getByText("Test network: these coins have no value")).toBeVisible();
  });

  it("never presents money that cannot be spent yet as spendable", async () => {
    render(<App />);
    const heading = await screen.findByRole("heading", { name: "You can spend now" });
    // The whole top row: the figure, the not-yet card beside it, the check.
    const card = heading.closest(".hero") as HTMLElement;
    // The headline figure is the spendable amount (once it has loaded).
    await waitFor(() => expect(heading.nextElementSibling).toHaveTextContent("10 KSTD"));
    expect(heading.nextElementSibling).not.toHaveTextContent("12.5");

    // The wallet's line keeps the two apart too: never one blended total.
    const line = within(card).getByText(/In your wallet/);
    expect(line).toHaveTextContent("10 KSTD spendable now");
    expect(line).toHaveTextContent("2.50 KSTD not spendable yet");
    expect(line).not.toHaveTextContent("12.5");

    // The rest is set apart, labelled, and explained.
    const pending = within(card).getByLabelText("Not spendable yet");
    expect(within(pending).getByText("2.50 KSTD")).toBeVisible();
    expect(within(pending).getByText(/becomes spendable about 100 minutes/)).toBeVisible();
    // No blended total anywhere on the card (ux-guide.md §1).
    expect(within(pending).queryByText(/Total including/)).toBeNull();
    expect(card).not.toHaveTextContent("12.5");
    expect(within(pending).queryByText(/Change coming back/)).toBeNull();
  });

  it("sends money in three steps, with the cost stated before anything moves", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });

    // Step 1: say who and how much.
    await openSection(user, "Send and receive");
    const review = screen.getByRole("button", { name: "Review send" });
    await user.type(screen.getByLabelText(/^Their Keystead address/), "rkstd1notreal");
    expect(await screen.findByText(/not a valid Keystead address/)).toBeVisible();
    expect(review).toBeDisabled();
    await user.clear(screen.getByLabelText(/^Their Keystead address/));
    await user.type(screen.getByLabelText(/^Their Keystead address/), ADDRESS);
    expect(await screen.findByText("This is a valid Keystead address.")).toBeVisible();
    expect(screen.getByText(/You have 10 KSTD · daily limit \$1,000 left today/)).toBeVisible();
    await user.type(screen.getByLabelText(/^Amount/), "1.5");

    // Step 2: review. Nothing has been sent yet.
    await user.click(review);
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    expect(screen.getByText(/1\.50000478 KSTD/)).toBeVisible();
    expect(screen.getByText("Once a send goes out, it can't be undone.")).toBeVisible();
    expect(screen.getByRole("alert")).toHaveTextContent("You have not sent to this address before");
    expect(fake.calls).not.toContain("confirmSend");

    // Step 3: confirm.
    await user.click(screen.getByRole("button", { name: /^Send [\d.]+ KSTD$/ }));
    expect(await screen.findByRole("heading", { name: "Sent" })).toBeVisible();
    expect(fake.calls.filter((c) => c === "confirmSend")).toHaveLength(1);
  });

  it("schedules a large payment to a new address instead of sending it", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Send and receive");
    await user.type(screen.getByLabelText(/^Their Keystead address/), ADDRESS);
    await user.type(screen.getByLabelText(/^Amount/), "600");
    await screen.findByText("This is a valid Keystead address.");
    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(
      await screen.findByRole("heading", { name: "This payment needs a safety wait" }),
    ).toBeVisible();
    expect(screen.getByText(/If someone is rushing you to send/)).toBeVisible();
    expect(screen.queryByRole("button", { name: /^Send [\d.]+ KSTD$/ })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Schedule (wait 24 hours)" }));
    expect(await screen.findByRole("heading", { name: "Scheduled" })).toBeVisible();
    expect(screen.getByText(/Nothing has been sent or signed/)).toBeVisible();
    expect(fake.calls).toContain("scheduleSend");
    expect(fake.calls).not.toContain("confirmSend");
  });
  it("lets the user back out of a payment", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Send and receive");
    await user.type(screen.getByLabelText(/^Their Keystead address/), ADDRESS);
    await user.type(screen.getByLabelText(/^Amount/), "1.5");
    await screen.findByText("This is a valid Keystead address.");
    await user.click(screen.getByRole("button", { name: "Review send" }));
    await user.click(await screen.findByRole("button", { name: "Go back and change" }));
    expect(await screen.findByRole("heading", { name: "Send money" })).toBeVisible();
    expect(fake.calls).toContain("cancelSend");
    expect(fake.calls).not.toContain("confirmSend");
  });

  it("shows what was earned in the last 24 hours and 7 days, as the wallet summed it", async () => {
    // The wallet's own totals over every reward it holds: far more than the
    // history page Home lists would add up to.
    fake.state.earned = ["12.5", "312.75"];
    render(<App />);
    await screen.findByRole("heading", { name: "You can spend now" });
    expect(await screen.findByText(/^\+12\.5\d* KSTD earned today \(24h\)$/)).toBeVisible();
    expect(screen.getByText(/^\+312\.75 KSTD earned this week \(7d\)$/)).toBeVisible();
  });

  it("hides an earned line while its total is zero", async () => {
    fake.state.earned = ["0", "3"];
    render(<App />);
    expect(await screen.findByText(/^\+3(\.0+)? KSTD earned this week \(7d\)$/)).toBeVisible();
    expect(screen.queryByText(/earned today/)).toBeNull();
  });

  it("shows no earned line with nothing earned", async () => {
    render(<App />);
    await screen.findByRole("heading", { name: "You can spend now" });
    expect(screen.queryByText(/KSTD earned/)).toBeNull();
  });

  it("keeps the other figures fresh while one call never answers, and says updating", async () => {
    render(<App />);
    const strip = await screen.findByLabelText("Wallet status");
    await waitFor(() => expect(within(strip).getByText("10 KSTD")).toBeVisible());
    expect(screen.queryAllByText("Updating: showing the last figures received")).toHaveLength(0);
    // The overview call stops answering; a payment then arrives in history.
    fake.state.overviewStuck = true;
    fake.state.arriving = true;
    // History's own lane still answers: the sidebar flags the payment.
    expect(await screen.findByText("Send and receive (1 arriving)", {}, { timeout: 5000 })).toBeVisible();
    // The strip keeps its last figures, and says so quietly (once: Home
    // leaves KSTD's figures to the strip) when the call is out past its
    // timeout; Activity, answered, says nothing.
    const notes = await screen.findAllByText("Updating: showing the last figures received", {}, { timeout: 9000 });
    expect(notes).toHaveLength(1);
    expect(strip.parentElement).toContainElement(notes[0]);
    expect(within(strip).getByText("10 KSTD")).toBeVisible();
    // Answered at last: the marker goes.
    fake.state.overviewStuck = false;
    await act(async () => fake.state.answerOverview?.());
    await waitFor(
      () => expect(screen.queryAllByText("Updating: showing the last figures received")).toHaveLength(0),
      { timeout: 1000 },
    );
  }, 20_000);

  it("shows a payment arriving, apart from the money already there", async () => {
    fake.state.arriving = true;
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "You can spend now" });

    // Home: counted as not spendable, with the reason.
    const pending = await screen.findByLabelText("Not spendable yet");
    expect(within(pending).getByText("4.20 KSTD")).toBeVisible();
    expect(within(pending).getByText(/on its way to you, waiting for confirmation/)).toBeVisible();
    // The spendable headline did not move.
    expect(screen.getByRole("heading", { name: "You can spend now" }).nextElementSibling).toHaveTextContent(
      "10 KSTD",
    );

    // The sidebar itself says something is arriving, from anywhere in the app.
    const tab = screen.getByRole("button", { name: "Send and receive (1 arriving)" });
    await user.click(tab);

    // Receive: the arriving payment has its own section, clearly unconfirmed.
    const payments = await screen.findByLabelText("Payments to you");
    expect(within(payments).getByRole("heading", { name: "Arriving now" })).toBeVisible();
    expect(within(payments).getByText("Payment on its way")).toBeVisible();
    expect(within(payments).getByText("+4.2 KSTD")).toBeVisible();
    expect(within(payments).getByText("Waiting for confirmation")).toBeVisible();
    expect(within(payments).getByRole("status")).toHaveTextContent("You cannot spend this yet");
    // Confirmed payments from others are listed separately; mining rewards
    // and the user's own payments do not appear here at all.
    expect(within(payments).getByRole("heading", { name: "Recently received" })).toBeVisible();
    expect(within(payments).getByText("+7 KSTD")).toBeVisible();
    expect(within(payments).getAllByText("Confirmed")).toHaveLength(1);
    expect(within(payments).queryByText(/Mined|Sent/)).toBeNull();
  });

  it("says so when nothing is arriving", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "You can spend now" });
    await openReceive(user);
    const payments = await screen.findByLabelText("Payments to you");
    expect(within(payments).getByText(/Nothing on its way right now/)).toBeVisible();
  });

  it("shows Send and Receive as two tabs, one at a time, opened from Home's buttons", async () => {
    const user = userEvent.setup();
    render(<App />);
    const home = (await screen.findByRole("heading", { name: "Your money" })).parentElement as HTMLElement;
    await user.click(within(home).getByRole("button", { name: "Receive" }));
    expect(await screen.findByRole("tab", { name: "Receive" })).toHaveAttribute("aria-selected", "true");
    expect(await screen.findByLabelText("Your address")).toBeVisible();
    expect(screen.queryByRole("heading", { name: "Send money" })).toBeNull();
    await user.click(screen.getByRole("tab", { name: "Send" }));
    expect(await screen.findByRole("heading", { name: "Send money" })).toBeVisible();
    expect(screen.queryByLabelText("Your address")).toBeNull();
    await openSection(user, "Home");
    await user.click(within(await screen.findByRole("group", { name: "What do you want to do?" })).getByRole("button", { name: "Send" }));
    expect(await screen.findByRole("tab", { name: "Send" })).toHaveAttribute("aria-selected", "true");
  });

  it("shows an address and QR code to receive money", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openReceive(user);
    expect(await screen.findByLabelText("Your address")).toHaveTextContent(ADDRESS);
    expect(screen.getByRole("img", { name: "QR code of your address" })).toBeVisible();
    expect(screen.getByRole("button", { name: "Copy address" })).toBeEnabled();
  });

  it("mines only when asked, with one button, and always says whether it is on", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    // Opening the wallet did not start anything.
    expect(fake.calls).not.toContain("minerStart");

    await openSection(user, "Mine");
    expect(await screen.findByText("Mining is off")).toBeVisible();
    expect(fake.calls).not.toContain("minerStart");

    await user.click(screen.getByRole("button", { name: "Start mining" }));
    expect(await screen.findByText("Mining is on")).toBeVisible();
    expect(screen.getByText(/Using 8 of your processor's 16 threads/)).toBeVisible();
    expect(screen.getByText(/12\.4 million tries per second/)).toBeVisible();
    expect(screen.getByText(/Blocks found since you started: 2/)).toBeVisible();
    // The lane, in plain words (ADR 0067).
    expect(screen.getByText("CPU mining")).toBeVisible();
    // No jargon in Simple mode.
    expect(screen.queryByText(/hashrate|SHA-256|RandomX/i)).toBeNull();

    await user.click(screen.getByRole("button", { name: "Stop mining" }));
    expect(await screen.findByText("Mining is off")).toBeVisible();
    expect(fake.calls.filter((c) => c === "minerStop")).toHaveLength(1);
  });

  it("shows the test market on a test network, read-only, in Swap's market method and on Trade (ADR 0123)", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Swap");
    await user.click(within(screen.getByRole("group", { name: "How to swap" })).getByRole("button", { name: /Market swap/ }));
    expect(await screen.findByText("Test market")).toBeVisible();
    expect(await screen.findByText(/test balance 0\.006001 BTC/)).toBeVisible();
    expect(await screen.findByLabelText("You get about 7,600 KSTD")).toBeVisible();
    expect(screen.getByRole("button", { name: "Review trade" })).toBeDisabled();
    await openSection(user, "Trade (coming soon)");
    expect(await screen.findByText("Custodial")).toBeVisible();
    expect(screen.queryByRole("button", { name: "Review trade" })).toBeNull();
    for (const c of ["confirmTrade", "previewOrder", "confirmOrder", "cancelOrder"]) expect(fake.calls).not.toContain(c);
  });

  it("keeps Swap and Trade in the sidebar in both modes, each with what it's for", async () => {
    for (const advanced of [false, true]) {
      fake.state.advanced = advanced;
      const user = userEvent.setup();
      const { unmount } = render(<App />);
      await screen.findByRole("heading", { name: "Your money" });
      const nav = within(screen.getByRole("navigation", { name: "Sections" }));
      // Self-custody swaps work on test networks (hash locks on), so Swap
      // isn't "Coming soon" here; Trade waits for the market.
      const swap = nav.getByRole("button", { name: "Swap" });
      expect(swap).toHaveTextContent("Instantly convert one coin for another");
      expect(nav.getByRole("button", { name: "Trade (coming soon)" })).toHaveTextContent("Live markets and orders");
      await user.click(swap);
      expect(await screen.findByRole("heading", { name: "Swap" })).toBeVisible();
      const methods = within(screen.getByRole("group", { name: "How to swap" }));
      expect(methods.getByRole("button", { name: /Self-custody swap/ })).toHaveAttribute("aria-pressed", "true");
      expect(methods.getByRole("button", { name: /Market swap/ })).toBeVisible();
      unmount();
    }
    expect(fake.calls).not.toContain("confirmTrade");
  });

  it("opens Swap from Home's convert button", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    // Home's button, not the sidebar's (both say Swap now it's live here).
    const nav = screen.getByRole("navigation", { name: "Sections" });
    const home = screen.getAllByRole("button", { name: "Swap" }).filter((b) => !nav.contains(b));
    expect(home).toHaveLength(1);
    await user.click(home[0]);
    expect(await screen.findByRole("group", { name: "How to swap" })).toBeVisible();
  });

  it("on mainnet, Swap's self-custody method says hash locks aren't on here; the market method still previews", async () => {
    fake.state.mainnet = true;
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Swap (coming soon)");
    expect(await screen.findByText(/Self-custody swaps aren't switched on for this network yet/)).toBeVisible();
    await user.click(within(screen.getByRole("group", { name: "How to swap" })).getByRole("button", { name: /Market swap/ }));
    expect(screen.getByRole("button", { name: "Review trade" })).toBeDisabled();
    expect(fake.calls).not.toContain("previewTrade");
  });

  it("lets you choose a pool or solo; on a test network Start mines for the chosen pool", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    const ways = within(await screen.findByRole("group", { name: "How do you want to mine?" }));
    expect(ways.getByRole("button", { name: /Mine solo/ })).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByText(/Solo mining is luck-based/)).toBeVisible();
    expect(screen.queryByRole("list", { name: "Pools you can join" })).toBeNull();
    // Pool mining works here: no "Coming soon", no preview words.
    expect(ways.getByRole("button", { name: /Join a pool/ })).not.toHaveTextContent("Coming soon");

    await user.click(ways.getByRole("button", { name: /Join a pool/ }));
    expect(ways.getByRole("button", { name: /Join a pool/ })).toHaveAttribute("aria-pressed", "true");
    const pools = within(await screen.findByRole("list", { name: "Pools you can join" }));
    const official = pools.getByRole("button", { name: /Keystead official pool/ });
    expect(official).toHaveAttribute("aria-pressed", "true");
    // The official pool's own figures; no sample pools on a test network.
    expect(official).toHaveTextContent("411 kH/s");
    expect(official).toHaveTextContent("10 KSTD");
    expect(pools.getAllByRole("button")).toHaveLength(1);
    expect(screen.queryByText(/Ridgeline/)).toBeNull();
    expect(screen.queryByText(/opens in a later version/)).toBeNull();
    expect(screen.getByText(/This pool finds a large share of blocks/)).toBeVisible();
    // What the official pool pays, and that XMR comes through P2Pool, not
    // the pool or this app (owner, 2026-12-14).
    expect(
      screen.getByText(/The official pool pays KSTD, BTC and LTC\. Monero miners can also merge-mine Keystead through P2Pool/),
    ).toBeVisible();
    expect(fake.calls).not.toContain("minerStart");

    await user.click(screen.getByRole("button", { name: "Start mining" }));
    await waitFor(() => expect(fake.calls).toContain("minerStart"));
    expect(fake.state.minerPool).toEqual({
      cpu: "stratum+tcp://127.0.0.1:3333",
      gpu: "stratum+tcp://127.0.0.1:3333",
    });
  });

  it("shows mining machines where to connect, without driving them", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    // Only with "Join a pool": a machine always mines for a pool.
    expect(screen.queryByText("Have a mining machine (ASIC)?")).toBeNull();
    await user.click(await screen.findByRole("button", { name: /Join a pool/ }));
    const summary = await screen.findByText("Have a mining machine (ASIC)?");
    // Collapsed, and the address asked for only once it is opened.
    expect(fake.calls).not.toContain("miningAddress");
    await user.click(summary);
    const sha = within(await screen.findByRole("region", { name: "SHA-256 machines" }));
    expect(sha.getByText("stratum+tcp://127.0.0.1:3334")).toBeVisible();
    expect(sha.getByText("tkstd1qminingaddress.rig1")).toBeVisible();
    expect(sha.getByText("65,536")).toBeVisible();
    expect(sha.getByText(/kind that mine Bitcoin/)).toBeVisible();
    // Jargon explained where it appears.
    expect(sha.getByText(/How hard each piece of work/)).toBeVisible();
    const scrypt = within(screen.getByRole("region", { name: "Scrypt machines" }));
    expect(scrypt.getByText("stratum+tcp://127.0.0.1:3335")).toBeVisible();
    // The password names nothing: where the test coins are paid is linked
    // by a signed message, never by the machine's login.
    expect(scrypt.getByText(/Mines Keystead and test litecoin at the same time/)).toBeVisible();
    expect(scrypt.getAllByText("x")[0]).toBeVisible();
    expect(screen.queryByText(/ltc=/)).toBeNull();
    const linking = within(screen.getByRole("region", { name: "Get paid in Bitcoin and Litecoin" }));
    expect(linking.getByText(/Until then the pool keeps them for you/)).toBeVisible();
    expect(fake.calls).not.toContain("linkPoolAddresses");
    await user.click(linking.getByRole("button", { name: "Link my addresses" }));
    await waitFor(() => expect(fake.calls).toContain("linkPoolAddresses"));
    expect(await linking.findByText(/Linked\. The pool pays the test coins/)).toBeVisible();
    expect(linking.getByText(/testnet4, which this app doesn't show yet/)).toBeVisible();
    expect(linking.queryByRole("button", { name: /Link my/ })).toBeNull();
    // Simple mode: no protocol details.
    expect(screen.queryByText(/Version rolling/)).toBeNull();
    // Nothing here starts or stops anything.
    expect(fake.calls).not.toContain("minerStart");
  });

  it("offers to link again when the pool no longer has the link", async () => {
    const user = userEvent.setup();
    fake.state.poolLink = {
      ...fake.state.poolLink,
      linked: true,
      linkedBtc: "tb1qbtcaddress",
      linkedLtc: "tltc1qltcaddress",
      confirmed: false,
    };
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: /Join a pool/ }));
    await user.click(await screen.findByText("Have a mining machine (ASIC)?"));
    const linking = within(await screen.findByRole("region", { name: "Get paid in Bitcoin and Litecoin" }));
    expect(linking.getByText(/The pool no longer has your link/)).toBeVisible();
    expect(linking.queryByText(/^Linked\./)).toBeNull();
    await user.click(linking.getByRole("button", { name: /Link my/ }));
    expect(await linking.findByText(/Linked\. The pool pays the test coins/)).toBeVisible();
  });

  it("shows what the pool holds for the wallet apart from its balance", async () => {
    const user = userEvent.setup();
    fake.state.poolHoldings = {
      coins: [
        { coin: "KSTD", maturing: "4.95", owed: "12.5", inPayout: "0", any: true, addressSet: true },
        { coin: "BTC", maturing: "0", owed: "0", inPayout: "0", any: false, addressSet: false },
        { coin: "LTC", maturing: "0", owed: "0.0125", inPayout: "0.5", any: true, addressSet: false },
      ],
    };
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: /Join a pool/ }));
    const held = within(await screen.findByRole("region", { name: "Held for you by the pool" }));
    expect(held.getByText(/Not in your wallet yet/)).toBeVisible();
    expect(held.getByText(/4.95 KSTD maturing/)).toBeVisible();
    expect(held.getByText("12.5 KSTD waiting for the next payout")).toBeVisible();
    expect(held.getByText("0.5 LTC being paid to you now")).toBeVisible();
    // Nothing held in BTC: not listed. LTC with no address: says how.
    expect(held.queryByText("Bitcoin")).toBeNull();
    expect(held.getByText(/no Litecoin address for you yet/)).toBeVisible();
  });

  it("shows nothing held when the pool holds nothing or can't be read", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: /Join a pool/ }));
    await waitFor(() => expect(fake.calls).toContain("poolHoldings"));
    expect(screen.queryByRole("region", { name: "Held for you by the pool" })).toBeNull();
  });

  it("shows the machines' full settings in Advanced mode, worker name included", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await user.click(screen.getByRole("checkbox", { name: "Advanced" }));
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: /Join a pool/ }));
    await user.click(await screen.findByText("Have a mining machine (ASIC)?"));
    const name = await screen.findByLabelText(/Machine name/);
    await user.clear(name);
    await user.type(name, "farm 2!");
    const sha = within(screen.getByRole("region", { name: "SHA-256 machines" }));
    expect(sha.getByText("tkstd1qminingaddress.farm2")).toBeVisible();
    expect(sha.getByText(/Version rolling \(ASICBoost\): mask 1fffe000/)).toBeVisible();
    expect(sha.getByText(/Lowest difficulty: 64/)).toBeVisible();
    const scrypt = within(screen.getByRole("region", { name: "Scrypt machines" }));
    expect(scrypt.getByText(/Litecoin difficulty units/)).toBeVisible();
  });

  it("says a lane with no parent coin pays KSTD only, and on mainnet without test-coin words (owner, 2026-12-20)", () => {
    const lane = (algo: string) => ({
      algo,
      url: `stratum+tcp://pool.example:${algo === "sha256d" ? 3334 : 3335}`,
      rate: "–",
      startDifficulty: "65,536",
      minDifficulty: "64",
      parent: null,
    });
    const pool = { ...fake.state.pools[0], asic: [lane("sha256d"), lane("scrypt")] };
    const { unmount } = render(<MineAsic pool={pool} advanced={false} testNetwork={false} />);
    expect(screen.getByText("Your machine mines Keystead only and is paid in KSTD.")).toBeInTheDocument();
    expect(document.body.textContent).not.toMatch(/test network|test coins|bitcoin|litecoin/i);
    unmount();
    render(<MineAsic pool={pool} advanced={false} testNetwork />);
    expect(
      screen.getByText("On this test network your machine mines Keystead only, and earns test coins with no value."),
    ).toBeInTheDocument();
  });

  it("mines solo when Mine solo is chosen", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: "Start mining" }));
    await waitFor(() => expect(fake.calls).toContain("minerStart"));
    expect(fake.state.minerPool).toBeNull();
  });

  it("shows a dash for a figure the pool didn't give, never a sample", async () => {
    fake.state.pools = [{ ...fake.state.pools[0], cpuRate: "–", gpuRate: "–", feeBp: null, shareBp: null, miners: null, minPayout: "–" }];
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: /Join a pool/ }));
    const official = within(await screen.findByRole("list", { name: "Pools you can join" })).getByRole("button", {
      name: /Keystead official pool/,
    });
    expect(official).toHaveTextContent("CPU –");
    expect(official).not.toHaveTextContent("%");
    expect(screen.queryByText(/This pool finds a large share of blocks/)).toBeNull();
  });

  it("mines each lane for the pool address typed in Advanced mode", async () => {
    fake.state.gpus = ["Radeon RX 5700 XT"];
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await user.click(screen.getByRole("checkbox", { name: "Advanced" }));
    await openSection(user, "Mine");
    expect(await screen.findByText("Mining against: this wallet's node")).toBeVisible();
    await user.click(screen.getByRole("button", { name: /Join a pool/ }));
    const cpu = await screen.findByLabelText(/Pool address for the processor/);
    expect(cpu).toHaveValue("stratum+tcp://127.0.0.1:3333");
    const gpu = screen.getByLabelText(/Pool address for the graphics card/);
    await user.clear(cpu);
    await user.type(cpu, "stratum+tcp://my.pool:1");
    await user.clear(gpu);
    await user.type(gpu, "stratum+tcp://my.pool:2");
    await user.click(screen.getByRole("button", { name: "Start mining" }));
    await waitFor(() => expect(fake.calls).toContain("minerStart"));
    expect(fake.state.minerPool).toEqual({ cpu: "stratum+tcp://my.pool:1", gpu: "stratum+tcp://my.pool:2" });
  });

  it("where the backend lists no pool, says pools aren't open, shows no invented figures, and Start mines solo", async () => {
    fake.state.pools = [];
    const user = userEvent.setup();
    render(<Mine advanced={true} />);
    // Solo's note suggests no pool where none can be joined.
    expect(await screen.findByText(/Solo mining is luck-based/)).toBeVisible();
    await waitFor(() => expect(fake.calls).toContain("miningPools"));
    expect(document.body.textContent ?? "").not.toMatch(/join a pool\./);
    await user.click(await screen.findByRole("button", { name: /Join a pool/ }));
    expect(screen.getByRole("button", { name: /Join a pool/ })).toHaveTextContent("Coming soon");
    expect(
      screen.getByText("Pools aren't open on this network yet, so there are none to choose. Start mines solo with this computer."),
    ).toBeVisible();
    // No pool list, and none of the old sample figures anywhere.
    expect(screen.queryByRole("list", { name: "Pools you can join" })).toBeNull();
    expect(screen.queryByText(/Preview\./)).toBeNull();
    for (const sample of [/Ridgeline/, /keystead\.example/, /Network share/, /Min payout/, /1,240/, /411 kH\/s/, /34%/]) {
      expect(document.body.textContent ?? "").not.toMatch(sample);
    }
    expect(screen.queryByLabelText(/Pool address for the processor/)).toBeNull();
    await user.click(screen.getByRole("button", { name: "Start mining" }));
    await waitFor(() => expect(fake.calls).toContain("minerStart"));
    expect(fake.state.minerPool).toBeNull();
  });

  it("on mainnet lists the official pool, says it pays KSTD only, and Start mines for it", async () => {
    // Mainnet's official pool runs from genesis (ADR 0105's addendum).
    const user = userEvent.setup();
    render(<Mine advanced={false} testNetwork={false} />);
    const ways = within(await screen.findByRole("group", { name: "How do you want to mine?" }));
    await waitFor(() => expect(fake.calls).toContain("miningPools"));
    // Pools are open here: no "Coming soon", and solo's note suggests a pool.
    expect(ways.getByRole("button", { name: /Join a pool/ })).not.toHaveTextContent("Coming soon");
    expect(await screen.findByText(/If you'd rather earn a little every day, join a pool\./)).toBeVisible();
    await user.click(ways.getByRole("button", { name: /Join a pool/ }));
    const pools = within(await screen.findByRole("list", { name: "Pools you can join" }));
    expect(pools.getByRole("button", { name: /Keystead official pool/ })).toHaveAttribute("aria-pressed", "true");
    expect(screen.queryByText(/Pools aren't open on this network yet/)).toBeNull();
    // KSTD on every lane on mainnet, never "BTC and LTC".
    expect(screen.getByText(/The official pool pays KSTD on every lane, mining machines included\./)).toBeVisible();
    expect(screen.queryByText(/pays KSTD, BTC and LTC/)).toBeNull();
    await user.click(screen.getByRole("button", { name: "Start mining" }));
    await waitFor(() => expect(fake.calls).toContain("minerStart"));
    expect(fake.state.minerPool).toEqual({
      cpu: "stratum+tcp://127.0.0.1:3333",
      gpu: "stratum+tcp://127.0.0.1:3333",
    });
  });

  it("in Simple mode says when mining starts at launch, then that the launch signal is arriving (ADR 0126)", async () => {
    const launch = Math.floor(Date.now() / 1000) + 3 * 86_400;
    const when = new Date(launch * 1000);
    fake.state.minerWaitingForLaunch = launch;
    fake.state.minerProblem = `waiting for the launch beacon: drand round 35109412, published at Unix time ${launch}`;
    const user = userEvent.setup();
    const simple = render(<Mine advanced={false} testNetwork={false} />);
    await user.click(await screen.findByRole("button", { name: "Start mining" }));
    const date = new Intl.DateTimeFormat("en-GB", { day: "numeric", month: "long", timeZone: "UTC" }).format(when);
    const time = new Intl.DateTimeFormat("en-GB", { hour: "2-digit", minute: "2-digit", hourCycle: "h23", timeZone: "UTC" }).format(when);
    const local = new Intl.DateTimeFormat("en-GB", { weekday: "short", day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" }).format(when);
    expect(
      await screen.findByText(`Mining starts at launch: ${date}, ${time} UTC (${local} your time). Your miner will start by itself.`),
    ).toBeVisible();
    // Never the node's technical words in Simple mode.
    expect(screen.queryByText(/launch beacon|drand|Unix time/)).toBeNull();
    simple.unmount();

    // Advanced mode keeps the technical status.
    const advanced = render(<Mine advanced={true} testNetwork={false} />);
    expect(await screen.findByText(/waiting for the launch beacon: drand round 35109412/)).toBeVisible();
    expect(screen.queryByText(/Mining starts at launch/)).toBeNull();
    advanced.unmount();

    // Any other problem still shows in Simple mode while waiting.
    fake.state.minerProblem = "could not reach the node";
    const other = render(<Mine advanced={false} testNetwork={false} />);
    expect(await screen.findByText(/Mining starts at launch/)).toBeVisible();
    expect(await screen.findByText(/could not reach the node/)).toBeVisible();
    other.unmount();
    fake.state.minerProblem = `waiting for the launch beacon: drand round 35109412, published at Unix time ${launch}`;

    // Past the launch time, until block 1 exists.
    fake.state.minerWaitingForLaunch = Math.floor(Date.now() / 1000) - 30;
    render(<Mine advanced={false} testNetwork={false} />);
    expect(await screen.findByText("Launch signal arriving, mining starts in a moment.")).toBeVisible();
    expect(screen.queryByText(/Mining starts at launch/)).toBeNull();
  });

  it("words the launch wait in every language, with the date in UTC", () => {
    const launch = 1_798_131_600; // 2026-12-24 17:00:00 UTC
    const before = launch - 60;
    const cases: [keyof typeof allMessages, RegExp][] = [
      ["en", /^Mining starts at launch: 24 December, 17:00 UTC \(.+ your time\)\. Your miner will start by itself\.$/],
      ["es", /^La minería empieza con el lanzamiento: 24 de diciembre, 17:00 UTC/],
      ["pt-BR", /^A mineração começa no lançamento: 24 de dezembro, 17:00 UTC/],
      ["ru", /^Майнинг начнётся с запуском сети: 24 декабря, 17:00 UTC/],
      ["zh-CN", /^挖矿将在上线时开始：12月24日 17:00 UTC/],
    ];
    for (const [locale, expected] of cases) {
      const t = allMessages[locale].earn.mine;
      expect(launchNote({ running: true, waiting_for_launch: launch }, false, t, locale, before)).toMatch(expected);
      // After the launch time: the short line, in that language.
      expect(launchNote({ running: true, waiting_for_launch: launch }, false, t, locale, launch + 5)).toBe(t.launchArriving);
      // Not waiting, not mining, or Advanced mode: nothing.
      expect(launchNote({ running: true, waiting_for_launch: null }, false, t, locale, before)).toBeNull();
      expect(launchNote({ running: false, waiting_for_launch: launch }, false, t, locale, before)).toBeNull();
      expect(launchNote({ running: true, waiting_for_launch: launch }, true, t, locale, before)).toBeNull();
    }
  });

  it("shows a lane's accepted and rejected shares while it mines for a pool", async () => {
    fake.state.minerShares = { accepted: 212, rejected: 1 };
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: "Start mining" }));
    expect(await screen.findByText("Shares: 212 accepted · 1 rejected")).toBeVisible();
  });

  it("says when mining is getting ready, and when it runs in the low-memory mode", async () => {
    fake.state.minerPreparing = true;
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: "Start mining" }));
    expect(await screen.findByText(/Getting ready to mine/)).toBeVisible();

    fake.state.minerPreparing = false;
    fake.state.minerLowMemory = true;
    // A warning, with what fast mode needs when the shortfall isn't known.
    const warning = await screen.findByText(/fast mode needs about 2\.8 GB of free memory/, {}, { timeout: 3000 });
    expect(warning).toBeVisible();
    expect(warning).toHaveClass("note-warn");
    expect(screen.queryByText(/Getting ready to mine/)).toBeNull();
  });

  it("says how much memory to free for fast mode, and the threads the processor's cache suits", async () => {
    fake.state.minerLowMemory = true;
    fake.state.memoryToFree = 12;
    fake.state.suggestedThreads = 6;
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: "Start mining" }));
    const warning = await screen.findByText(/Free about 1\.2 GB more memory/);
    expect(warning).toHaveClass("note-warn");
    expect(warning).toHaveTextContent("Your processor's cache suits about 6 mining threads.");
    // Only a suggestion: nothing was started with it.
    expect(fake.calls.filter((c) => c === "minerStart")).toHaveLength(1);
  });

  it("suggests a thread count where threads are set in Advanced mode, and none when the cache is unknown", async () => {
    fake.state.advanced = true;
    fake.state.suggestedThreads = 6;
    const user = userEvent.setup();
    const { unmount } = render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    expect(await screen.findByText(/Your processor's cache suits about 6 mining threads\./)).toBeVisible();
    // The field stays as the user left it: the suggestion isn't filled in.
    expect(screen.getByLabelText(/Processor threads to use/)).toHaveValue("");
    unmount();

    fake.state.suggestedThreads = null;
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    expect(await screen.findByLabelText(/Processor threads to use/)).toBeVisible();
    expect(screen.queryByText(/cache suits/)).toBeNull();
  });

  it("with the processor lane at its cap, says so instead of \"Mining is on\" and points to the graphics card", async () => {
    fake.state.gpus = ["AMD Radeon RX 5700 XT"];
    fake.state.minerCapped = true;
    fake.state.laneRoom = { cpu: false, gpu: true };
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: "Start mining" }));
    expect(await screen.findByText("Paused: lane cap")).toBeVisible();
    expect(screen.queryByText("Mining is on")).toBeNull();
    const note = screen.getByText(/RandomX \(CPU\) is at its 40-block cap/);
    expect(note).toHaveClass("note-warn");
    expect(note).toHaveTextContent("KawPow (GPU) still has room: you can switch on your graphics card in Advanced mode.");
    // Never the node's raw text.
    expect(screen.queryByText(/algorithm 2 has 40/)).toBeNull();
    // Still switched on: Stop stays, and the cap lifts by itself.
    expect(screen.getByRole("button", { name: "Stop mining" })).toBeVisible();
    fake.state.minerCapped = false;
    expect(await screen.findByText("Mining is on", {}, { timeout: 3000 })).toBeVisible();
    expect(screen.queryByText(/40-block cap/)).toBeNull();
  });

  it("with no lane that has room, says mining resumes by itself", async () => {
    fake.state.minerCapped = true;
    fake.state.laneRoom = { cpu: false, gpu: false };
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: "Start mining" }));
    expect(await screen.findByText("Paused: lane cap")).toBeVisible();
    expect(screen.getByText(/RandomX \(CPU\) is at its 40-block cap/)).toHaveTextContent(
      "Mining starts again by itself as soon as that share drops.",
    );
    expect(screen.queryByText(/still has room/)).toBeNull();
  });

  it("with one lane capped and the other mining, the headline stays on and the capped lane says so", async () => {
    fake.state.gpus = ["AMD Radeon RX 5700 XT"];
    fake.state.autoGpu = 0;
    fake.state.gpuCapped = true;
    fake.state.laneRoom = { cpu: true, gpu: false };
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: "Start mining" }));
    expect(await screen.findByText("Mining is on")).toBeVisible();
    expect(screen.queryByText("Paused: lane cap")).toBeNull();
    expect(screen.getByText(/KawPow \(GPU\) is at its 40-block cap/)).toHaveTextContent("RandomX (CPU) keeps mining.");
    expect(screen.getByText("Graphics card: waiting, KawPow is at its cap")).toBeVisible();
    // Both lanes capped: nothing is mined, so the headline says paused.
    fake.state.minerCapped = true;
    expect(await screen.findByText("Paused: lane cap", {}, { timeout: 3000 })).toBeVisible();
  });

  it("never says mining is on while no lane hashes: one lane capped, the other paused", async () => {
    fake.state.gpus = ["AMD Radeon RX 5700 XT"];
    fake.state.autoGpu = 0;
    fake.state.minerCapped = true;
    fake.state.laneRoom = { cpu: false, gpu: true };
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: "Start mining" }));
    // The card still mines: on, and the processor's cap said.
    expect(await screen.findByText("Mining is on")).toBeVisible();
    expect(screen.getByText(/RandomX \(CPU\) is at its 40-block cap/)).toHaveTextContent("KawPow (GPU) keeps mining.");
    // The card pauses to cool down: nothing hashes now.
    fake.state.gpuPaused = "hot";
    expect(await screen.findByText("Paused: lane cap", {}, { timeout: 3000 })).toBeVisible();
    expect(screen.queryByText("Mining is on")).toBeNull();
    expect(screen.getByText(/RandomX \(CPU\) is at its 40-block cap/)).toHaveTextContent(
      "Mining starts again by itself",
    );
    // The cap lifts while the card is still hot: the processor mines again.
    fake.state.minerCapped = false;
    expect(await screen.findByText("Mining is on", {}, { timeout: 3000 })).toBeVisible();
  });

  it("says paused, not on, when every running lane is paused", async () => {
    fake.state.paused = "battery";
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: "Start mining" }));
    expect(await screen.findByText("Paused", { selector: ".state" })).toBeVisible();
    expect(screen.queryByText("Mining is on")).toBeNull();
    expect(screen.queryByText("Paused: lane cap")).toBeNull();
  });

  it("labels the graphics card's states in plain words, the DAG build included", async () => {
    fake.state.gpus = ["AMD Radeon RX 5700 XT"];
    fake.state.autoGpu = 0;
    fake.state.gpuPreparing = true;
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: "Start mining" }));
    expect(await screen.findByText(/Graphics card: building its dataset \(DAG\)/)).toBeVisible();
    fake.state.gpuPreparing = false;
    expect(await screen.findByText("Graphics card: mining", {}, { timeout: 3000 })).toBeVisible();
    fake.state.gpuPaused = "hot";
    expect(await screen.findByText("Graphics card: paused to cool down", {}, { timeout: 3000 })).toBeVisible();
  });

  it("keeps the graphics card off in Simple mode and says why", async () => {
    fake.state.gpus = ["AMD Radeon RX 5700 XT"];
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: "Start mining" }));
    expect(await screen.findByText(/Your graphics card can mine too/)).toBeVisible();
    expect(screen.queryByRole("button", { name: /Mine on AMD/ })).toBeNull();
    expect(fake.calls).not.toContain("minerStartGpu");
  });

  it("mines on the processor and the graphics card from one button when the card's heat can be read", async () => {
    fake.state.gpus = ["AMD Radeon RX 5700 XT"];
    fake.state.autoGpu = 0;
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    expect(await screen.findByText(/Each one pauses by itself if it gets too hot/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Start mining" }));
    // Both lanes, named in plain words, from the one button (ADR 0067).
    expect(await screen.findByText("CPU mining · GPU mining")).toBeVisible();
    expect(await screen.findByText(/Graphics card: 16\.6 million tries per second/)).toBeVisible();
    expect(fake.calls).not.toContain("minerStartGpu");
    expect(screen.queryByText(/Your graphics card can mine too/)).toBeNull();
    // A hot card pauses only itself, and the screen says so.
    fake.state.gpuPaused = "hot";
    expect(await screen.findByText(/The graphics card is paused to cool down/)).toBeVisible();
    expect(screen.getByText(/12\.4 million tries per second/)).toBeVisible();
    // One Stop stops both.
    await user.click(screen.getByRole("button", { name: "Stop mining" }));
    expect(await screen.findByText("Mining is off")).toBeVisible();
  });

  it("mines on the graphics card when switched on in Advanced mode, both lanes named", async () => {
    fake.state.gpus = ["AMD Radeon RX 5700 XT"];
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: "Start mining" }));
    await user.click(await screen.findByRole("button", { name: "Mine on AMD Radeon RX 5700 XT" }));
    expect(await screen.findByText("CPU mining · GPU mining")).toBeVisible();
    expect(await screen.findByText(/Graphics card: 16\.6 million tries per second/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Stop mining on AMD Radeon RX 5700 XT" }));
    expect(fake.calls).toContain("minerStopGpu");
  });

  it("in Advanced mode the processor and the graphics card switch apart, the card at a chosen intensity", async () => {
    fake.state.gpus = ["Card A"];
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.selectOptions(await screen.findByLabelText(/Graphics card intensity/), "low");
    await user.click(screen.getByRole("button", { name: "Mine on Card A" }));
    expect(fake.state.gpuIntensity).toBe("low");
    expect(await screen.findByText("Intensity: low")).toBeVisible();
    // The card mines alone: no processor figures.
    expect(await screen.findByText("GPU mining")).toBeVisible();
    expect(screen.queryByText(/of your processor's/)).toBeNull();
    // The processor joins, then stops on its own; the card keeps going.
    await user.click(screen.getByRole("button", { name: "Mine on the processor" }));
    expect(await screen.findByText("CPU mining · GPU mining")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Stop mining on the processor" }));
    expect(fake.calls).toContain("minerStopCpu");
    expect(await screen.findByText("GPU mining")).toBeVisible();
  });

  it("with two graphics cards, only the one mining offers to stop", async () => {
    fake.state.gpus = ["Card A", "Card B"];
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: "Start mining" }));
    await user.click(await screen.findByRole("button", { name: "Mine on Card B" }));
    expect(await screen.findByRole("button", { name: "Stop mining on Card B" })).toBeEnabled();
    expect(
      screen.getByRole("button", { name: "Mine on Card A (stop the other card first)" }),
    ).toBeDisabled();
    expect(screen.queryByRole("button", { name: "Stop mining on Card A" })).toBeNull();
  });

  it("shows the algorithm and mode in Advanced mode", async () => {
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: "Start mining" }));
    expect(await screen.findByText("Algorithm: RandomX (CPU)")).toBeVisible();
    expect(screen.getByText("Mode: fast (2.3 GB of memory)")).toBeVisible();
  });

  it("explains a pause in plain words", async () => {
    fake.state.paused = "battery";
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: "Start mining" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Paused while your computer runs on battery");
  });

  it("stakes in three steps and says plainly what locking means", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "You can spend now" });

    // Step 1: open the tab and say how much.
    await openSection(user, "Earn");
    expect(await screen.findByRole("note")).toHaveTextContent(
      "Staking pays once voting starts on this network. Until then staked coins earn nothing.",
    );
    expect(screen.queryByLabelText("Staking rewards earned")).toBeNull();
    expect(await screen.findByText(/At least 10 KSTD\. You can stake up to 10 KSTD/)).toBeVisible();
    expect(screen.getByText("Nothing staked.")).toBeVisible();
    await user.type(screen.getByLabelText(/How much to stake/), "1");
    await user.click(screen.getByRole("button", { name: "Review" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("smallest amount you can stake");

    await user.clear(screen.getByLabelText(/How much to stake/));
    await user.type(screen.getByLabelText(/How much to stake/), "5");
    // Step 2: review. Nothing is locked yet.
    await user.click(screen.getByRole("button", { name: "Review" }));
    expect(await screen.findByRole("heading", { name: "Check before you stake" })).toBeVisible();
    expect(screen.getByText(/you cannot spend them while they are\s+staked/)).toBeVisible();
    expect(screen.getByRole("heading", { name: "Check before you stake" }).parentElement).toHaveTextContent(
      /unlocking takes about 1 day/,
    );
    expect(fake.calls).not.toContain("confirmStaking");
    // The app asks again in a window of its own (review M4), as for a payment.
    expect(screen.getByRole("heading", { name: "Check before you stake" }).parentElement).toHaveTextContent(
      /asks once more, in a window of its own, showing the amount/,
    );

    // Step 3: confirm (the native approval is part of this step).
    await user.click(screen.getByRole("button", { name: "Stake now" }));
    expect(await screen.findByRole("heading", { name: "Staked" })).toBeVisible();
    expect(fake.calls.filter((c) => c === "confirmStaking")).toHaveLength(1);
    await user.click(screen.getByRole("button", { name: "Done" }));

    // The stake is listed, and Home shows it as locked, not spendable.
    const list = await screen.findByLabelText("Your staked coins");
    // Listed on the left, and shown on the right as the chosen stake.
    expect((await within(list).findAllByText("5 KSTD"))[0]).toBeVisible();
    expect(within(list).getByText("Starts counting in about 1 day")).toBeVisible();
    expect(within(list).getByRole("status")).toHaveTextContent(
      "Voting has not started on this network yet. It begins once at least 16 stakes",
    );
    await user.click(screen.getByRole("button", { name: "Home" }));
    const pending = await screen.findByLabelText("Not spendable yet");
    // (The home figures refresh every two seconds.)
    expect(
      await within(pending).findByText(/Staked\. Still yours, but locked/, undefined, { timeout: 4000 }),
    ).toBeVisible();
    expect(screen.getByRole("heading", { name: "You can spend now" }).nextElementSibling).toHaveTextContent(
      "5 KSTD",
    );
    expect(within(screen.getByLabelText("Wallet status")).getByText("5 KSTD staked")).toBeVisible();
  });

  it("hands a stake's votes to a helper node after a review, and says when it moves", async () => {
    fake.state.staked = true;
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "You can spend now" });
    await openSection(user, "Earn");

    // This computer votes for it; the helper list opens on "Helper node".
    expect((await screen.findAllByText("This computer"))[0]).toBeVisible();
    await user.click(await screen.findByRole("button", { name: /^Helper node/ }));
    const list = await screen.findByRole("group", { name: "Pick a helper" });
    const card = within(list).getByRole("group", { name: /Keystead seed 1/ });
    expect(card).toHaveTextContent("Founder-run");
    expect(card).toHaveTextContent("Working");
    expect(card).toHaveTextContent("5.00%");
    expect(card).toHaveTextContent("39 / 40");
    // 2,790 of a 20,398 cap: 14%, not nearly full.
    expect(card).toHaveTextContent("Capacity (toward the cap)14%");
    expect(screen.getByText(/1% network fee/)).toBeVisible();

    // Review: plain words, the coins stay; nothing sent until confirmed.
    await user.click(within(card).getByRole("button", { name: "Delegate to Keystead seed 1 (New Jersey)" }));
    expect(await screen.findByRole("heading", { name: "Hand votes to a helper" })).toBeVisible();
    const review = screen.getByRole("heading", { name: "Hand votes to a helper" }).parentElement!;
    expect(review).toHaveTextContent(/5 KSTD stays in your wallet, and only you can unstake it/);
    expect(review).toHaveTextContent(/keeps 5.00% of each vote's reward/);
    expect(review).toHaveTextContent(/Takes effectin about 12 hours/);
    expect(review).toHaveTextContent(/No password needed/);
    expect(fake.calls).not.toContain("confirmDelegation");
    await user.click(screen.getByRole("button", { name: "Hand over votes" }));
    await waitFor(() => expect(fake.calls).toContain("confirmDelegation"));
    // Waiting for the next daily checkpoint.
    expect(
      await screen.findByText(/Moves to Keystead seed 1 \(New Jersey\) in about 10 hours/, undefined, {
        timeout: 12000,
      }),
    ).toBeVisible();
  }, 20000);

  it("unstakes with the waiting time stated up front", async () => {
    fake.state.staked = true;
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "You can spend now" });
    await openSection(user, "Earn");

    await user.click(await screen.findByRole("button", { name: "Unstake" }));
    expect(await screen.findByRole("heading", { name: "Check before you unstake" })).toBeVisible();
    expect(screen.getByRole("heading", { name: "Check before you unstake" }).parentElement).toHaveTextContent(
      /4\.999996 KSTD will be spendable in about 1 day/,
    );
    await user.click(screen.getByRole("button", { name: "Go back" }));
    expect(fake.calls).toContain("cancelStaking");
    expect(fake.calls).not.toContain("confirmStaking");

    await user.click(await screen.findByRole("button", { name: "Unstake" }));
    await user.click(await screen.findByRole("button", { name: "Unstake now" }));
    expect(await screen.findByRole("heading", { name: "Unlocking started" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Done" }));
    const list = await screen.findByLabelText("Your staked coins");
    expect(await within(list).findByText("Spendable in about 1 day")).toBeVisible();
    expect(within(list).getByText("Nothing staked.")).toBeVisible();
    // (Voting is on by now in this world.) The rate and what was earned
    // are shown.
    expect(screen.getByRole("note")).toHaveTextContent("Staking pays about 12.50% a year right now");
    expect(screen.getByLabelText("Staking rewards earned")).toHaveTextContent("0.25 KSTD");
  });

  it("shows a staking breakdown in Advanced mode only", async () => {
    fake.state.staked = true;
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "You can spend now" });
    await openSection(user, "Earn");
    await screen.findByRole("button", { name: "Unstake" });
    expect(screen.queryByLabelText("Staking breakdown")).toBeNull();
    expect(screen.queryByLabelText("Stake details")).toBeNull();

    await user.click(screen.getByRole("checkbox", { name: "Advanced" }));
    const breakdown = await screen.findByLabelText("Staking breakdown");
    expect(breakdown).toHaveTextContent("Voting stake on the whole network: 250 KSTD");
    expect(breakdown).toHaveTextContent("Stakes count 1440 blocks after they are locked");
    expect(screen.getByLabelText("Stake details")).toHaveTextContent(
      "ab:0 · locked in block 80 · counts from block 1520",
    );
  });

  it("lists history in plain words, with technical detail only in Advanced", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Home");
    const list = (await screen.findByRole("heading", { name: "Activity" })).parentElement as HTMLElement;
    expect(within(list).getByText("Sent", { selector: "strong" })).toBeVisible();
    expect(within(list).getByText("Received", { selector: "strong" })).toBeVisible();
    expect(within(list).getByText("Waiting for confirmation")).toBeVisible();
    expect(within(list).getByText("−1.5 KSTD")).toBeVisible();
    expect(within(list).queryByText(/confirmations/)).toBeNull();

    // A fresh mining reward is in a block, but it is not called "Confirmed":
    // it says it cannot be spent yet, and for how long.
    expect(within(list).getAllByText("Mined")).toHaveLength(2);
    expect(within(list).getByText("Not spendable yet: 80 more blocks")).toBeVisible();
    // A mined block shows how the stakers voted on it; one with no votes
    // yet says nothing (never "0 of 0").
    expect(within(list).getAllByText(/Approved by/)).toHaveLength(1);
    expect(within(list).getByText("Approved by 4 of 5 stakers")).toBeVisible();
    // One spendable reward; the other is final, which says more.
    expect(within(list).getAllByText("Spendable")).toHaveLength(1);
    expect(within(list).getByText("Final")).toBeVisible();
    expect(within(list).getAllByText("Confirmed")).toHaveLength(1);
    // Payment for the wallet's stakes voting is named as such.
    expect(within(list).getByText("Staking reward")).toBeVisible();

    await user.click(screen.getByRole("checkbox", { name: "Advanced" }));
    expect(within(list).getAllByText(/confirmations/)).toHaveLength(5);
  });
});

describe("waiting times", () => {
  it("are given in everyday units", async () => {
    const { waitText } = await import("./screens/Stake");
    expect(waitText(0)).toBe("about a minute");
    expect(waitText(20)).toBe("about 20 minutes");
    expect(waitText(300)).toBe("about 5 hours");
    expect(waitText(1440)).toBe("about 1 day");
    expect(waitText(4320)).toBe("about 3 days");
  });
});

describe("settings and everyday states", () => {
  it("tightens the limit at once, and loosens it only with the password and a wait", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Spending safety" }));
    const kstd = within(await screen.findByRole("group", { name: "KSTD, until it has a market price" }));
    expect(kstd.getByText("Sending limit:").closest("li")).toHaveTextContent(
      "1000 KSTD in any 24 hours",
    );

    await user.selectOptions(kstd.getByLabelText("Sending limit"), "100");
    await user.click(kstd.getByRole("button", { name: "Save" }));
    expect(await kstd.findByText("Saved. It applies now.")).toBeVisible();
    expect(fake.state.limit).toBe("100");

    await user.selectOptions(kstd.getByLabelText("Sending limit"), "none");
    await user.click(kstd.getByRole("button", { name: "Save" }));
    expect(await kstd.findByRole("alert")).toHaveTextContent("password is not right");
    await user.type(kstd.getByLabelText(/^Password/), "right password");
    await user.click(kstd.getByRole("button", { name: "Save" }));
    expect(await kstd.findByText(/the looser part takes effect on/)).toBeVisible();
    expect(await kstd.findByText(/If you did not ask for this/)).toBeVisible();
    await user.click(kstd.getByRole("button", { name: "Cancel this change" }));
    expect(await kstd.findByText("Cancelled. Your settings stay as they are.")).toBeVisible();
    expect(fake.state.pendingLimit).toBeUndefined();
    // The dollar limits never moved.
    expect(fake.state.usdLimit).toBe("1000");
  });

  it("sets one wallet-wide limit in dollars, by the same rules", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Spending safety" }));
    const usd = within(await screen.findByRole("group", { name: "All coins, in dollars" }));
    expect(usd.getByText("Sending limit:").closest("li")).toHaveTextContent(
      "$1000 in any 24 hours · $1000 left right now",
    );
    expect(usd.getByText(/Large payments to new addresses/).closest("li")).toHaveTextContent(
      "$200 or more",
    );
    expect(usd.getByRole("option", { name: "$1000 in any 24 hours (recommended)" })).toBeTruthy();
    expect(usd.getByRole("option", { name: "$200 or more (recommended)" })).toBeTruthy();

    await user.selectOptions(usd.getByLabelText("Sending limit"), "500");
    await user.click(usd.getByRole("button", { name: "Save" }));
    expect(await usd.findByText("Saved. It applies now.")).toBeVisible();
    expect(fake.state.usdLimit).toBe("500");
    expect(fake.state.limit).toBe("1000");

    await user.selectOptions(usd.getByLabelText("Sending limit"), "5000");
    await user.type(usd.getByLabelText(/^Password/), "right password");
    await user.click(usd.getByRole("button", { name: "Save" }));
    expect(await usd.findByText(/the looser part takes effect on/)).toBeVisible();
    expect(await usd.findByText(/sending limit \$5000 in any 24 hours/)).toBeVisible();
    await user.click(usd.getByRole("button", { name: "Cancel this change" }));
    expect(await usd.findByText("Cancelled. Your settings stay as they are.")).toBeVisible();
    expect(fake.state.usdPendingLimit).toBeUndefined();
  });

  it("stops fetching prices only with the password and a 24-hour wait", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Spending safety" }));
    const prices = within(await screen.findByRole("group", { name: "Prices" }));
    expect(
      prices.getByText("Turning this off takes 24 hours and needs your password: it protects your daily limit."),
    ).toBeVisible();

    await user.click(prices.getByRole("button", { name: "Stop fetching prices" }));
    expect(await prices.findByRole("alert")).toHaveTextContent("needs your password");
    expect(fake.state.priceFeedOffAt).toBeNull();

    await user.type(prices.getByLabelText(/^Password/), "right password");
    await user.click(prices.getByRole("button", { name: "Stop fetching prices" }));
    expect(await prices.findByText(/You can turn them back on until then/)).toBeVisible();
    expect(await prices.findByText(/If you did not ask for this/)).toBeVisible();

    await user.click(prices.getByRole("button", { name: "Keep fetching prices" }));
    expect(await prices.findByText("Prices are fetched again.")).toBeVisible();
    expect(fake.state.priceFeedOffAt).toBeNull();
  });

  it("turns fetching prices back on at once, without the password", async () => {
    openWallet();
    fake.state.priceFeedOn = false;
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Spending safety" }));
    const prices = within(await screen.findByRole("group", { name: "Prices" }));
    expect(prices.getByText("Prices are not being fetched.")).toBeVisible();
    expect(prices.queryByLabelText(/^Password/)).toBeNull();
    await user.click(prices.getByRole("button", { name: "Fetch prices again" }));
    expect(await prices.findByText("Prices are fetched again.")).toBeVisible();
    expect(fake.state.priceFeedOn).toBe(true);
    expect(await prices.findByText("Prices are fetched from several exchanges every few minutes.")).toBeVisible();
  });

  it("checks the recovery words without showing them", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    expect(screen.getByText(/never asks for your recovery words or password/)).toBeVisible();
    await user.click(await screen.findByRole("button", { name: "Check my recovery words" }));
    await user.type(screen.getByLabelText("Your password"), "wrong");
    await user.click(screen.getByRole("button", { name: "Continue" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("not right");
    await user.clear(screen.getByLabelText("Your password"));
    await user.type(screen.getByLabelText("Your password"), "right password");
    await user.click(screen.getByRole("button", { name: "Continue" }));
    await user.type(await screen.findByLabelText("Word number 3"), "word3");
    await user.type(screen.getByLabelText("Word number 7"), "wrong");
    await user.type(screen.getByLabelText("Word number 12"), "word12");
    await user.click(screen.getByRole("button", { name: "Check" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("does not match");
    await user.clear(screen.getByLabelText("Word number 7"));
    await user.type(screen.getByLabelText("Word number 7"), "word7");
    await user.click(screen.getByRole("button", { name: "Check" }));
    expect(await screen.findByText(/Your recovery words are correct/)).toBeVisible();
    expect(screen.queryByText("word5")).toBeNull();

    // Cancelling, or leaving Settings, ends a check-up in Rust too.
    fake.calls.length = 0;
    await user.click(screen.getByRole("button", { name: "Back to wallet" }));
    expect(fake.calls).toContain("cancelCheckup");
  });

  it("changes the password with the current one, typed twice", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("button", { name: "Change password" }));
    const form = screen.getByRole("region", { name: "Changing your password" });
    const fill = async (current: string, next: string, again: string) => {
      for (const [label, value] of [
        ["Current password", current],
        ["New password", next],
        ["The new password again", again],
      ] as const) {
        const field = within(form).getByLabelText(label);
        await user.clear(field);
        if (value) await user.type(field, value);
      }
      await user.click(within(form).getByRole("button", { name: "Change password" }));
    };
    await fill("right password", "a new password", "another one");
    expect(await within(form).findByRole("alert")).toHaveTextContent("not the same");
    await fill("wrong", "a new password", "a new password");
    expect(await within(form).findByRole("alert")).toHaveTextContent("not right");
    await fill("right password", "a new password", "a new password");
    expect(await within(form).findByText(/Your password was changed/)).toBeVisible();
    expect(fake.calls).toContain("changePassword");
  });

  it("cancels again when a check-up finishes unlocking after the user left", async () => {
    openWallet();
    let unlock = () => {};
    fake.state.checkupGate = new Promise<void>((resolve) => {
      unlock = resolve;
    });
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("button", { name: "Check my recovery words" }));
    await user.type(screen.getByLabelText("Your password"), "right password");
    await user.click(screen.getByRole("button", { name: "Continue" }));
    // Left while Rust is still unlocking: that first cancel can run before
    // the check-up starts, so the screen cancels again once it finishes.
    await user.click(screen.getByRole("button", { name: "Back to wallet" }));
    unlock();
    await waitFor(() => {
      const started = fake.calls.lastIndexOf("startCheckup");
      expect(started).toBeGreaterThanOrEqual(0);
      expect(fake.calls.slice(started)).toContain("cancelCheckup");
    });
  });

  it("says plainly when the wallet is offline or stuck", async () => {
    openWallet();
    fake.state.connection = "offline";
    const { unmount } = render(<App />);
    expect(await screen.findByText(/You are offline/)).toHaveTextContent("Your money is safe");
    expect(screen.getByText("Offline: not connected to the network")).toBeVisible();
    unmount();
    // A wallet ahead of its own node (back from light mode) says the node
    // is catching up, not the wallet.
    fake.state.connection = "syncing";
    const overview = await (await import("./api")).api.overview();
    expect((await import("./screens/Main")).syncText({ ...overview, wallet_height: 130 })).toBe(
      "This computer's node is catching up: block 120 of 130",
    );
    fake.state.connection = "stuck";
    render(<App />);
    expect(await screen.findByText(/Your balance may be out of date/)).toBeVisible();
  });

  it("welcomes a new empty wallet", async () => {
    openWallet();
    fake.state.empty = true;
    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByText("Your wallet is ready. It is empty for now.")).toBeVisible();
    expect(screen.getByText("Recovery words checked ✓")).toBeVisible();
    expect(screen.getByText(/only your keys can move it/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Start mining" }));
    expect(await screen.findByRole("button", { name: /Start/ })).toBeVisible();
  });

  it("lists scheduled payments in History with Cancel", async () => {
    openWallet();
    fake.state.waiting = true;
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Home");
    const list = await screen.findByRole("list", { name: "Scheduled payments" });
    expect(list).toHaveTextContent("Waiting 24 hours · can cancel");
    await user.click(within(list).getByRole("button", { name: "Cancel" }));
    expect(fake.state.waiting).toBe(false);
  });
});

describe("staking start", () => {
  it("says when staking rewards start, and that staking early is fine", async () => {
    openWallet();
    fake.state.notStarted = true;
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Earn");
    expect(
      await screen.findByText(/Staking rewards start at block 20,160, in about 14 days/),
    ).toHaveTextContent(
      "once at least 16 stakes count. You can stake now: stakes confirmed by block 18,720 (about 1 day before) are old enough to earn from the start.",
    );
  });
});
describe("finality signing", () => {
  it("says plainly when signing stopped because the key signed elsewhere, and can start it here", async () => {
    openWallet();
    fake.state.advanced = true;
    fake.state.staked = true;
    fake.state.finality = "stopped";
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Earn");
    const part = await screen.findByLabelText("Finality signing");
    expect(part).toHaveTextContent("your staking key signed a vote on another computer");
    expect(part).toHaveTextContent("Only one computer may sign at a time");
    // No second, in-page confirm: the app's own window asks, naming the
    // risk (ADR 0086 item 11).
    await user.click(within(part).getByRole("button", { name: "Sign on this computer" }));
    expect(within(part).queryByRole("alert", { name: "Confirm finality signing" })).toBeNull();
    expect(fake.state.finality).toBe("watching");
    expect(await within(part).findByText(/Checking that no other computer signs/)).toBeVisible();
  });
});

describe("finality signing in Simple mode (ux-guide §6)", () => {
  it("is one status line, its controls in Advanced", async () => {
    openWallet();
    fake.state.staked = true;
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Earn");
    const part = await screen.findByLabelText("Finality signing");
    expect(part).toHaveTextContent("Finality signing: on.");
    expect(within(part).queryByRole("button")).toBeNull();
  });

  it("still warns in full when signing stopped, and says where to change it", async () => {
    openWallet();
    fake.state.staked = true;
    fake.state.finality = "stopped";
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Earn");
    const part = await screen.findByLabelText("Finality signing");
    expect(within(part).getByRole("alert")).toHaveTextContent("Only one computer may sign at a time");
    expect(part).toHaveTextContent("To change it, turn on Advanced mode.");
    expect(within(part).queryByRole("button")).toBeNull();
  });
});

describe("network-group check before signing", () => {
  it("says the wallet waits for the chain to be confirmed before it signs", async () => {
    openWallet();
    fake.state.staked = true;
    fake.state.finality = "confirming";
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Earn");
    const part = await screen.findByLabelText("Finality signing");
    expect(part).toHaveTextContent("4 different networks confirm the chain (2 so far)");
    expect(part).toHaveTextContent("2 Keystead seed servers do (1 so far)");
  });

  it("says plainly when no seed server can be reached either (ADR 0120)", async () => {
    openWallet();
    fake.state.staked = true;
    fake.state.finality = "confirming";
    fake.state.confirmingSeeds = 0;
    fake.state.seedsConnected = 0;
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Earn");
    const part = await screen.findByLabelText("Finality signing");
    expect(part).toHaveTextContent("This wallet isn't signing yet");
    expect(part).toHaveTextContent("no seed server can be reached");
  });

  it("doesn't call a connected seed that hasn't confirmed yet unreachable (ADR 0120, review)", async () => {
    openWallet();
    fake.state.staked = true;
    fake.state.finality = "confirming";
    fake.state.confirmingSeeds = 0;
    fake.state.seedsConnected = 1;
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Earn");
    const part = await screen.findByLabelText("Finality signing");
    expect(part).toHaveTextContent("2 Keystead seed servers do (0 so far)");
    expect(part).not.toHaveTextContent("can be reached");
  });

  it("offers no seed path when the release pins no seeds (ADR 0120, review)", async () => {
    openWallet();
    fake.state.staked = true;
    fake.state.finality = "confirming";
    fake.state.seedsPinned = false;
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Earn");
    const part = await screen.findByLabelText("Finality signing");
    expect(part).toHaveTextContent("4 different networks confirm the chain (2 so far)");
    expect(part).not.toHaveTextContent("seed server");
  });

  it("says it waits while a peer shows a different chain (ADR 0120)", async () => {
    openWallet();
    fake.state.staked = true;
    fake.state.finality = "conflict";
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Earn");
    const part = await screen.findByLabelText("Finality signing");
    expect(part).toHaveTextContent("shows a different version of the chain");
  });

  it("says why the first watch on this computer is longer (ADR 0120)", async () => {
    openWallet();
    fake.state.staked = true;
    fake.state.finality = "watching";
    fake.state.longWatch = true;
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Earn");
    const part = await screen.findByLabelText("Finality signing");
    expect(part).toHaveTextContent("First time signing on this computer");
  });

  it("says a second computer watching stops by itself if another one signs (ADR 0112)", async () => {
    openWallet();
    fake.state.staked = true;
    fake.state.finality = "watching";
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Earn");
    const part = await screen.findByLabelText("Finality signing");
    expect(part).toHaveTextContent("this one stops by itself");
  });
});

describe("burned stake", () => {
  it("says plainly that a burned stake is gone, and why", async () => {
    openWallet();
    fake.state.burned = true;
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Earn");
    const notice = await screen.findByRole("alert", { name: "Burned stake" });
    expect(notice).toHaveTextContent("of your stake was burned and can't be recovered");
    expect(notice).toHaveTextContent("let only one computer stake");
  });

  it("isn't shown when nothing was burned", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Earn");
    await screen.findByRole("heading", { name: "Unlocking" });
    expect(screen.queryByRole("alert", { name: "Burned stake" })).toBeNull();
  });
});

describe("many small coins", () => {
  it("are offered for combining on Send, and it says the money stays in the wallet", async () => {
    openWallet();
    fake.state.manyCoins = true;
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Send and receive");
    expect(await screen.findByText(/in many small coins/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Combine small coins" }));
    expect(await screen.findByRole("heading", { name: "Combine small coins" })).toBeVisible();
    expect(screen.getByText(/The money stays in your wallet/)).toBeVisible();
    expect(screen.getByText("0.00143457 KSTD")).toBeVisible();
    expect(screen.getByText("1,730.5 KSTD")).toBeVisible();
    // The fee in its own line.
    expect(screen.getByText(/Network fee spent/)).toHaveTextContent("0.00143457 KSTD");
    expect(screen.queryByText(/This\s+cannot be undone/)).toBeNull();
    await user.click(screen.getByRole("button", { name: "Combine now" }));
    expect(await screen.findByRole("heading", { name: "Combined" })).toBeVisible();
    expect(fake.calls).toContain("confirmSend");
  });

  it("are not mentioned when there are few", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Send and receive");
    expect(await screen.findByRole("heading", { name: "Send money" })).toBeVisible();
    expect(screen.queryByRole("button", { name: "Combine small coins" })).toBeNull();
    expect(fake.calls).toContain("overview");
  });
});

describe("payments to yourself", () => {
  it("are listed with what moved, never as 0, and without a minus sign", async () => {
    openWallet();
    fake.state.selfPay = true;
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Home");
    const row = async (id: string) =>
      within(
        (await screen.findAllByRole("button")).find((b) => b.getAttribute("data-txid") === id) as HTMLElement,
      );
    const confirmed = await row("5e".repeat(32));
    expect(confirmed.getByText("Sent to yourself")).toBeVisible();
    expect(confirmed.getByText("2 KSTD")).toBeVisible();
    // Taken back out of its block: no made-up figure.
    const unknown = await row("5f".repeat(32));
    expect(unknown.getByText("Amount shown once it is in a block again")).toBeVisible();
  });
});

describe("light mode", () => {
  it("is offered before setup, with its limits said plainly, and applies after a restart", async () => {
    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByText(/its own full node on this computer \(recommended\)/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Change how it connects" }));
    expect(screen.getByRole("heading", { name: "How this app connects" })).toBeVisible();
    await user.click(await screen.findByLabelText(/^Light mode/));
    expect(screen.getByRole("note")).toHaveTextContent("checks the mining work and the stakers' votes");
    expect(screen.getByRole("note")).toHaveTextContent("same attacker");
    expect(screen.getByText(/it doesn't prove anything/)).toBeVisible();
    expect(screen.getByRole("note")).toHaveTextContent("Keep large amounts in full-node mode");
    // No node listed: refused, plainly.
    await user.click(screen.getByRole("button", { name: "Save connection settings" }));
    expect(await screen.findByText("Light mode needs at least one node to connect to.")).toBeVisible();
    // Asked, refused by the back end, and nothing changed.
    expect(fake.calls).toContain("setConnectionSettings");
    expect(fake.state.saved).toEqual({ mode: "full", nodes: [] });
    // Before setup there is no wallet to lock, so that is not said.
    // One node: saved, with a word about the figures it cannot show.
    await user.type(screen.getByLabelText(/^Nodes to use/), "192.0.2.7:39333");
    expect(screen.getByText(/With one node, the pool totals/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Save connection settings" }));
    expect(await screen.findByText(/Light mode starts after a restart/)).toBeVisible();
    expect(fake.state.saved).toEqual({
      mode: "light",
      nodes: ["192.0.2.7:39333"],
      accept_connections: true,
      upnp_off: false,
      count_in_stats: true,
    });
    expect(screen.queryByText(/Your wallet is locked first/)).toBeNull();
    expect(screen.getByText(/Light mode starts after a restart/)).toBeVisible();
    // An unsaved change keeps Restart from applying something else.
    await user.click(screen.getByLabelText(/^Full node on this computer/));
    expect(screen.getByRole("button", { name: "Restart now" })).toBeDisabled();
    expect(screen.getByText(/Save your changes first/)).toBeVisible();
    await user.click(screen.getByLabelText(/^Light mode/));
    await user.click(screen.getByRole("button", { name: "Restart now" }));
    expect(fake.state.restarted).toBe(true);
  });

  it("offers the built-in seed nodes, said to be the project's, when light mode has no nodes", async () => {
    fake.state.seeds = ["seed1.testnet.example:39333", "seed2.testnet.example:39333"];
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Change how it connects" }));
    await user.click(await screen.findByLabelText(/^Light mode/));
    expect(screen.getByLabelText(/^Nodes to use/)).toHaveValue(
      "seed1.testnet.example:39333\nseed2.testnet.example:39333",
    );
    expect(screen.getByText(/run by the Keystead project/)).toBeVisible();
    // Another node added: no longer only the project's, so not said.
    await user.type(screen.getByLabelText(/^Nodes to use/), "{Enter}192.0.2.7:39333");
    expect(screen.queryByText(/run by the Keystead project/)).toBeNull();
    await user.click(screen.getByRole("button", { name: "Save connection settings" }));
    expect(await screen.findByText(/Light mode starts after a restart/)).toBeVisible();
    expect(fake.state.saved).toEqual({
      mode: "light",
      nodes: ["seed1.testnet.example:39333", "seed2.testnet.example:39333", "192.0.2.7:39333"],
      accept_connections: true,
      upnp_off: false,
      count_in_stats: true,
    });
  });

  it("says on the welcome screen when a saved mode starts after a restart", async () => {
    fake.state.saved = { mode: "light", nodes: ["192.0.2.7:39333"] };
    render(<App />);
    expect(await screen.findByText(/Light mode is saved and starts after a\s+restart/)).toBeVisible();
  });

  it("can be switched back in Settings, which says what is running now", async () => {
    openWallet();
    fake.state.advanced = true;
    Object.assign(fake.state, {
      light: true,
      saved: { mode: "light", nodes: ["192.0.2.7:39333", "192.0.2.8:39333"] },
    });
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Connection" }));
    const card = within(screen.getByRole("heading", { name: "Connection" }).parentElement as HTMLElement);
    expect(card.getByText("light mode, using other people's nodes")).toBeVisible();
    expect(await card.findByLabelText(/^Nodes to use/)).toHaveValue("192.0.2.7:39333\n192.0.2.8:39333");
    // Nothing to restart for until something changes.
    expect(card.queryByRole("button", { name: "Restart now" })).toBeNull();
    await user.click(card.getByLabelText(/^Full node on this computer/));
    await user.click(card.getByRole("button", { name: "Save connection settings" }));
    expect(await card.findByText(/Full-node mode starts after a restart/)).toBeVisible();
    expect(fake.state.saved.mode).toBe("full");
    expect(card.getByRole("button", { name: "Restart now" })).toBeVisible();
  });

  it("offers a restart when only the node list changes, since it too applies then", async () => {
    openWallet();
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Connection" }));
    const card = within(screen.getByRole("heading", { name: "Connection" }).parentElement as HTMLElement);
    expect(card.queryByRole("button", { name: "Restart now" })).toBeNull();
    await user.type(await card.findByLabelText(/^Nodes to connect to/), "192.0.2.7:39333");
    await user.click(card.getByRole("button", { name: "Save connection settings" }));
    expect(await card.findByText(/The node list is used after a restart/)).toBeVisible();
    expect(card.getByRole("button", { name: "Restart now" })).toBeVisible();
    expect(fake.state.saved).toEqual({
      mode: "full",
      nodes: ["192.0.2.7:39333"],
      accept_connections: true,
      upnp_off: false,
      count_in_stats: true,
    });
  });

  it("lets a full node accept connections, on unless turned off, saying the address becomes public", async () => {
    openWallet();
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Connection" }));
    const card = within(screen.getByRole("heading", { name: "Connection" }).parentElement as HTMLElement);
    // On by default, with the router asked (owner 2026-11-20, ADR 0113).
    const box = await card.findByLabelText(/^Help the network/);
    expect(box).toBeChecked();
    expect(card.getByText(/Your address becomes public/)).toBeVisible();
    const router = card.getByLabelText(/^Open a port on my router/);
    expect(router).toBeChecked();
    expect(card.getByText(/asks it to open a port/)).toBeVisible();
    // The router choice turned off, and saved so.
    await user.click(router);
    await user.click(card.getByRole("button", { name: "Save connection settings" }));
    expect(await card.findByText(/after a restart/)).toBeVisible();
    expect(fake.state.saved).toEqual({
      mode: "full",
      nodes: [],
      accept_connections: true,
      upnp_off: true,
      count_in_stats: true,
    });
    // Not accepting: the router choice goes, and that is saved.
    await user.click(box);
    expect(card.queryByLabelText(/^Open a port on my router/)).toBeNull();
    await user.click(card.getByRole("button", { name: "Save connection settings" }));
    await waitFor(() => expect(fake.state.saved.accept_connections).toBe(false));
    // Light mode has no such choice.
    await user.click(card.getByLabelText(/^Light mode/));
    expect(card.queryByLabelText(/^Help the network/)).toBeNull();
  });

  it("says it is in light mode, marks the nodes' figures, and explains what needs a full node", async () => {
    openWallet();
    fake.state.light = true;
    const user = userEvent.setup();
    render(<App />);
    const strip = await screen.findByLabelText("Wallet status");
    expect(await within(strip).findByText("Light mode · 2 nodes · votes checked here · Up to date (block 120)")).toBeVisible();
    expect(within(strip).getByText("Shown by nodes, not verified")).toBeVisible();
    // A rate the nodes report is not offered as something to earn here.
    expect(within(strip).getByText("Earning by staking needs full-node mode")).toBeVisible();
    expect(within(strip).queryByText(/Pays 12.50%/)).toBeNull();

    await openSection(user, "Mine");
    expect(await screen.findByText(/Mining needs full-node mode/)).toBeVisible();
    expect(screen.queryByRole("button", { name: "Start mining" })).toBeNull();
    // Known from the start, not from the miner's answer.
    expect(fake.calls).not.toContain("minerStatus");

    await openSection(user, "Earn");
    expect(await screen.findByText(/Staking needs full-node mode/)).toBeVisible();
    expect(screen.queryByLabelText(/^How much to stake/)).toBeNull();
  });

  it("tells a light-mode staker their stakes earn nothing there, and still lets them unlock", async () => {
    openWallet();
    Object.assign(fake.state, { light: true, staked: true });
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Earn");
    expect(await screen.findByText(/In light mode your stakes do not vote/)).toBeVisible();
    expect(screen.queryByText(/Keep the app open: your stakes/)).toBeNull();
    // Unlocking still works, and a refusal is shown, not swallowed.
    fake.state.unstakeFails = true;
    await user.click(screen.getByRole("button", { name: /Unstake/ }));
    expect(await screen.findByText("You are offline, so sending is paused.")).toBeVisible();
  });

  it("says plainly when the nodes' figures are not available", async () => {
    openWallet();
    Object.assign(fake.state, { light: true, unavailable: true, staked: true, advanced: true });
    const user = userEvent.setup();
    render(<App />);
    const strip = await screen.findByLabelText("Wallet status");
    expect(await within(strip).findByText("Not available right now")).toBeVisible();
    expect(screen.getByText(/Dev fund total: not available right now/)).toBeVisible();
    expect(screen.queryByRole("button", { name: "Create 10 test blocks" })).toBeNull();
    await openSection(user, "Earn");
    expect(await screen.findByText(/Yearly rate for stakes that vote: not available/)).toBeVisible();
    expect(screen.getByText(/Voting stake on the whole network: not available/)).toBeVisible();
  });

  it("points to the node list when none of the nodes can be reached", async () => {
    openWallet();
    Object.assign(fake.state, { light: true, connection: "offline" });
    render(<App />);
    expect(await screen.findByText(/You are offline/)).toHaveTextContent(
      "check the list in Settings, under Connection",
    );
    expect(screen.getByText(/Offline: none of your nodes can be reached/)).toBeVisible();
  });

  it("warns of a node whose key changed and asks the app's own window to trust it", async () => {
    openWallet();
    Object.assign(fake.state, { light: true, advanced: true, keyChanged: true });
    const user = userEvent.setup();
    render(<App />);
    const nav = within(await screen.findByRole("navigation", { name: "Sections" }));
    await user.click(nav.getByRole("button", { name: "Node" }));
    const warning = await screen.findByText(/shows a different key than before/);
    expect(warning).toHaveTextContent("node.example.org:39333");
    expect(warning).toHaveTextContent("Someone may be in between");
    // The key to compare with what its operator reads out.
    const shown = "9f9f9f9f ".repeat(8).trim();
    expect(screen.getByLabelText("Key node.example.org:39333 shows now")).toHaveTextContent(shown);
    // One click: the app's own window then asks, in the same words (ADR
    // 0086 item 11), so there is no in-page "are you sure" too.
    await user.click(screen.getByRole("button", { name: "Trust its new key" }));
    expect(screen.queryByRole("button", { name: "Yes, trust its new key" })).toBeNull();
    expect(await screen.findByText(/its new key is trusted/)).toBeVisible();
    // Exactly the key shown is trusted, by the node's Settings entry.
    expect(fake.state.trusted).toBe(`node.example.org:39333 ${shown}`);
  });

  it("says the votes are checked here, and when only the mining was (header-v4 §4.5)", async () => {
    openWallet();
    Object.assign(fake.state, { light: true });
    const { unmount } = render(<App />);
    const strip = await screen.findByLabelText("Wallet status");
    expect(await within(strip).findByText(/votes checked here/)).toBeVisible();
    expect(screen.queryByText(/has checked only the mining work/)).toBeNull();
    unmount();
    fake.state.check = { label: "work_only", work_only_from: 90 };
    render(<App />);
    const later = await screen.findByLabelText("Wallet status");
    expect(await within(later).findByText(/backed by mining only since block 90/)).toBeVisible();
    const banner = screen.getByText(/Since block 90, this app treats the blocks as backed by mining/);
    expect(banner).toHaveTextContent("It still checked the stakers' votes");
    expect(banner).toHaveTextContent("until an app update covers them");
    expect(banner).toHaveTextContent("at least 4 nodes on different networks");
  });

  it("asks for an update when the network may use a rule it doesn't know, or it is old", async () => {
    openWallet();
    Object.assign(fake.state, { light: true, check: { upgrade_from: 100, checkpoint_outdated: true } });
    render(<App />);
    expect(await screen.findByText(/a rule this version of the app doesn't know/)).toHaveTextContent(
      "Update the app",
    );
    expect(screen.getByText(/Update the app to keep your balance checked/)).toBeVisible();
  });

  it("stops at a deep split, and Simple mode can't approve it", async () => {
    openWallet();
    Object.assign(fake.state, {
      light: true,
      check: {
        branch: "needs_approval",
        approval: { fork: "aa".repeat(32), fork_height: 100, tip: "bb".repeat(32), tip_height: 130, reason: "too_deep", blocks: 20 },
      },
    });
    render(<App />);
    const banner = await screen.findByText(/The network has split deeply/);
    expect(banner).toHaveTextContent("stays on the side it checked");
    expect(banner).toHaveTextContent("would undo the last 20 blocks");
    expect(banner).toHaveTextContent("Don't let anyone talk you into approving it");
    expect(screen.queryByRole("button", { name: "Approve" })).toBeNull();
    expect(fake.calls).not.toContain("approveLightFork");
  });

  it("approves a deep split on the Node tab only after typing the words", async () => {
    openWallet();
    Object.assign(fake.state, {
      light: true,
      advanced: true,
      check: {
        branch: "needs_approval",
        approval: { fork: "aa".repeat(32), fork_height: 100, tip: "bb".repeat(32), tip_height: 130, reason: "too_far_past_fork", blocks: 30 },
      },
    });
    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByText(/The network has split deeply/)).toHaveTextContent(
      "Review it on the Node tab",
    );
    const nav = within(await screen.findByRole("navigation", { name: "Sections" }));
    await user.click(nav.getByRole("button", { name: "Node" }));
    expect(await screen.findByText(/The network split at block 100/)).toHaveTextContent(
      "runs 30 blocks past the split",
    );
    const approve = screen.getByRole("button", { name: "Approve" });
    expect(approve).toBeDisabled();
    await user.type(screen.getByLabelText(/To approve, type/), "follow the other");
    expect(approve).toBeDisabled();
    await user.type(screen.getByLabelText(/To approve, type/), " branch");
    await user.click(approve);
    expect(await screen.findByText(/Approved. The wallet follows the other branch/)).toBeVisible();
    // Exactly the branch shown: its split and its tip.
    expect(fake.state.approved).toBe(`${"aa".repeat(32)} ${"bb".repeat(32)}`);
  });

  it("shows a heavier branch waiting for checks on the Node tab only", async () => {
    openWallet();
    Object.assign(fake.state, { light: true, check: { branch: "heavier_pending", pending_height: 125 } });
    const { unmount } = render(<App />);
    await screen.findByLabelText("Wallet status");
    expect(screen.queryByText(/heavier branch/)).toBeNull();
    unmount();
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    const nav = within(await screen.findByRole("navigation", { name: "Sections" }));
    await user.click(nav.getByRole("button", { name: "Node" }));
    expect(await screen.findByText(/A heavier branch is waiting for checks \(up to block 125\)/)).toBeVisible();
    expect(screen.getByText(/Mining work and the stakers' votes, on every block/)).toBeVisible();
    expect(screen.getByText("The first block")).toBeVisible();
  });

  it("starts a fresh approval form for another split, and shows a refusal", async () => {
    openWallet();
    const approval = { fork: "aa".repeat(32), fork_height: 100, tip: "bb".repeat(32), tip_height: 130, reason: "too_deep" as const, blocks: 20 };
    Object.assign(fake.state, {
      light: true,
      advanced: true,
      check: { branch: "needs_approval", approval, started_from: 80 },
    });
    const user = userEvent.setup();
    render(<App />);
    const nav = within(await screen.findByRole("navigation", { name: "Sections" }));
    await user.click(nav.getByRole("button", { name: "Node" }));
    expect(await screen.findByText(/Block 80, the checkpoint this version of the app ships with/)).toBeVisible();
    await user.type(await screen.findByLabelText(/To approve, type/), "follow the other branch");
    expect(screen.getByRole("button", { name: "Approve" })).toBeEnabled();
    // Another split appears before the click: the typed words don't carry over.
    fake.state.check = { ...fake.state.check, approval: { ...approval, fork: "cc".repeat(32), fork_height: 90 } };
    // The tab reads again every 2 seconds.
    expect(await screen.findByText(/The network split at block 90/, {}, { timeout: 4000 })).toBeVisible();
    expect(screen.getByLabelText(/To approve, type/)).toHaveValue("");
    expect(screen.getByRole("button", { name: "Approve" })).toBeDisabled();
    // A refusal from the back end is shown, and nothing is approved.
    fake.state.approveFails = true;
    await user.type(screen.getByLabelText(/To approve, type/), "follow the other branch");
    await user.click(screen.getByRole("button", { name: "Approve" }));
    expect(await screen.findByText(/Another split is waiting now/)).toBeVisible();
    expect(fake.state.approved).toBeNull();
  });

  it("says to update when the wallet is stuck behind a branch it can't finish checking", async () => {
    openWallet();
    Object.assign(fake.state, { light: true, connection: "stuck", check: { branch: "heavier_pending", pending_height: 140 } });
    render(<App />);
    expect(await screen.findByText(/No new block since/)).toHaveTextContent(
      "If this lasts, update the app",
    );
  });

  it("shortens a status warning to one line until More, but never an alert", async () => {
    openWallet();
    Object.assign(fake.state, { connection: "stuck", conflict: true });
    const user = userEvent.setup();
    render(<App />);
    const stuck = (await screen.findByText(/No new block since/)).closest(".banner") as HTMLElement;
    const more = within(stuck).getByRole("button", { name: "More" });
    expect(more).toHaveAttribute("aria-expanded", "false");
    expect(stuck.querySelector(".banner-short")).not.toBeNull();
    await user.click(more);
    expect(within(stuck).getByRole("button", { name: "Less" })).toHaveAttribute("aria-expanded", "true");
    expect(stuck.querySelector(".banner-short")).toBeNull();
    // An alert says what not to do, so it is never cut short.
    const alert = screen.getByText(/says different payments are final/);
    expect(alert).toHaveAttribute("role", "alert");
    expect(alert.closest(".banner")).toBeNull();
  });

  it("shows status warnings one at a time, the rest one click away", async () => {
    openWallet();
    Object.assign(fake.state, { light: true, keyChanged: true, connection: "offline" });
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(/You are offline/);
    const stack = screen.getByText(/You are offline/).closest(".banners") as HTMLElement;
    expect(stack).not.toHaveClass("banners-all");
    // The first one leads; the stylesheet hides the others until asked.
    const shown = stack.querySelectorAll(".banner");
    expect(shown[0]).toHaveTextContent("You are offline");
    expect(shown[1]).toHaveTextContent("A node you use looks different");
    await user.click(within(stack).getByRole("button", { name: "1 more warning" }));
    expect(stack).toHaveClass("banners-all");
    await user.click(within(stack).getByRole("button", { name: "Show one warning" }));
    expect(stack).not.toHaveClass("banners-all");
  });

  it("tells Simple mode plainly when a node's key changed", async () => {
    openWallet();
    Object.assign(fake.state, { light: true, keyChanged: true });
    render(<App />);
    expect(await screen.findByText(/A node you use looks different than before/)).toHaveTextContent(
      "turn on Advanced mode",
    );
  });
  it("shows the nodes in use, those set aside, and blocks taken on the nodes' word", async () => {
    openWallet();
    Object.assign(fake.state, { light: true, doubt: true, advanced: true });
    const user = userEvent.setup();
    render(<App />);
    const nav = within(await screen.findByRole("navigation", { name: "Sections" }));
    await user.click(nav.getByRole("button", { name: "Node" }));
    expect(await screen.findByRole("heading", { name: "Nodes in use (2)" })).toBeVisible();
    expect(within(screen.getByLabelText("Nodes in use")).getByText("192.0.2.8:39333")).toBeVisible();
    expect(within(screen.getByLabelText("Nodes in use")).getByText("88888888 ".repeat(8).trim())).toBeVisible();
    expect(screen.queryByLabelText("This node's key")).toBeNull();
    expect(screen.getByText(/Set aside for an hour/)).toHaveTextContent("198.51.100.9:39333");
    expect(screen.getByText(/1: older than this app's checkpoint/)).toBeVisible();
    expect(screen.queryByRole("table")).toBeNull();
    // ADR 0043: no node's key changed here.
    expect(screen.queryByText(/shows a different key than before/)).toBeNull();
    expect(screen.queryByText(/Transactions waiting for a block/)).toBeNull();
    // No console without this computer's own node.
    expect(screen.getByText(/The console reads from this computer's own node/)).toBeVisible();
    expect(screen.queryByRole("region", { name: "Console output" })).toBeNull();
  });

  it("marks payments the stakers may have cancelled, in the list and in the details", async () => {
    openWallet();
    Object.assign(fake.state, { light: true, doubt: true });
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Home");
    expect(await screen.findByText(/Some payments below are marked "possibly cancelled"/)).toBeVisible();
    const row = (await screen.findAllByRole("button")).find(
      (b) => b.getAttribute("data-txid") === "ee".repeat(32),
    ) as HTMLElement;
    expect(within(row).getByText("Possibly cancelled")).toBeVisible();
    // Never "Confirmed" beside it (ux-guide.md §1; ADR 0034).
    expect(within(row).queryByText("Confirmed")).toBeNull();
    expect(screen.getAllByText("Possibly cancelled")).toHaveLength(1);
    await user.click(row);
    expect(await screen.findByText(/went\s+by what most of your nodes said/)).toBeVisible();
  });

  it("shows a payment as Final once a final checkpoint covers it, and only then", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Home");
    const rowOf = async (txid: string) =>
      (await screen.findAllByRole("button")).find(
        (b) => b.getAttribute("data-txid") === txid,
      ) as HTMLElement;
    await user.click(await rowOf("ee".repeat(32)));
    expect(await screen.findByText("Final")).toBeVisible();
    expect(screen.getByText(/It can't be reversed/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: /Back/ }));
    // A reward still maturing: neither Final nor Confirmed.
    await user.click(await rowOf("bb".repeat(32)));
    expect(await screen.findByText("Not spendable yet")).toBeVisible();
    expect(screen.queryByText("Final")).toBeNull();
    expect(screen.queryByText("Confirmed")).toBeNull();
  });

  it("filters History by kind", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Home");
    const rows = () =>
      screen
        .getAllByRole("button")
        .map((b) => b.getAttribute("data-txid"))
        .filter((t) => t !== null);
    await screen.findAllByRole("button", { name: /Mined|Received|Sent/ });
    expect(rows()).toHaveLength(5);
    const show = within(screen.getByRole("group", { name: "Show" }));
    await user.click(show.getByRole("button", { name: "Sent" }));
    expect(rows()).toEqual(["aa".repeat(32)]);
    await user.click(show.getByRole("button", { name: "Mining" }));
    expect(rows()).toEqual(["bb".repeat(32), "dd".repeat(32)]);
    await user.click(show.getByRole("button", { name: "Staking" }));
    expect(rows()).toEqual(["de".repeat(32)]);
    await user.click(show.getByRole("button", { name: "Received" }));
    expect(rows()).toEqual(["ee".repeat(32)]);
    expect(show.getByRole("button", { name: "Received" })).toHaveAttribute("aria-pressed", "true");
  });

  it("says when a payment confirms and when it becomes final, in minutes", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Home");
    const rowOf = async (txid: string) =>
      (await screen.findAllByRole("button")).find(
        (b) => b.getAttribute("data-txid") === txid,
      ) as HTMLElement;
    // A final payment says so in the list.
    expect(within(await rowOf("de".repeat(32))).getByText("Final")).toBeVisible();
    // Confirmed, not final yet: how long until it is.
    await user.click(await rowOf("dd".repeat(32)));
    expect(await screen.findByText(/Final in about 25 minutes/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: /Back/ }));
    // Not confirmed yet: about a minute.
    await user.click(await rowOf("aa".repeat(32)));
    expect(await screen.findByText(/Confirming, about a minute/)).toBeVisible();
  });

  it("warns when another version of the network claims other final history, or block times lag", async () => {
    openWallet();
    Object.assign(fake.state, { conflict: true, lagging: true });
    render(<App />);
    expect(await screen.findByText(/says different payments are final/)).toBeVisible();
    expect(screen.getByText(/only the Keystead project's signed announcement/)).toBeVisible();
    expect(screen.getByText(/about 45 minutes behind the real/)).toBeVisible();
    expect(screen.getByText(/This wallet was offline a long time/)).toBeVisible();
  });

  it("never calls coins still unlocking after unstaking Confirmed", async () => {
    openWallet();
    Object.assign(fake.state, { unstaked: true });
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Home");
    const row = (await screen.findAllByRole("button")).find(
      (b) => b.getAttribute("data-txid") === "0a".repeat(32),
    ) as HTMLElement;
    expect(within(row).getByText("Not spendable yet: 30 more blocks")).toBeVisible();
    expect(within(row).queryByText("Confirmed")).toBeNull();
  });

  it("marks them on the Receive tab and Home too", async () => {
    openWallet();
    Object.assign(fake.state, { light: true, doubt: true });
    const user = userEvent.setup();
    render(<App />);
    // Home's recent list.
    expect(await screen.findByText(/Some payments below are marked/)).toBeVisible();
    expect(await screen.findByText("Possibly cancelled")).toBeVisible();
    await openReceive(user);
    const payments = within(await screen.findByLabelText("Payments to you"));
    expect(await payments.findByText("Possibly cancelled")).toBeVisible();
    expect(payments.getByText(/Some payments below are marked/)).toBeVisible();
  });
});

describe("signed messages", () => {
  it("signs a message with my address, with a warning first", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openReceive(user);
    await user.click(await screen.findByRole("button", { name: "Sign or verify a message" }));
    expect(await screen.findByText(/Only sign words you wrote yourself/)).toBeVisible();
    await waitFor(() =>
      expect(screen.getByLabelText("Sign with this address of yours")).toHaveValue(ADDRESS),
    );
    await user.type(screen.getByRole("textbox", { name: /^Message/ }), "I own this.");
    await user.click(screen.getByRole("button", { name: "Sign" }));
    expect(await screen.findByLabelText(/^Signature/)).toHaveValue("sig-for:I own this.");
  });

  it("keeps signing folded away until asked for", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openReceive(user);
    expect(await screen.findByRole("button", { name: "Sign or verify a message" })).toBeVisible();
    expect(screen.queryByText(/Only sign words you wrote yourself/)).toBeNull();
    expect(screen.queryByRole("button", { name: "Verify someone else" })).toBeNull();
  });

  it("checks someone else's signature and says plainly if it fails", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openReceive(user);
    await user.click(await screen.findByRole("button", { name: "Sign or verify a message" }));
    await user.click(await screen.findByRole("button", { name: "Verify someone else" }));
    await user.type(screen.getByLabelText("Their address"), ADDRESS);
    await user.type(screen.getByLabelText(/^The message/), "hello");
    await user.type(screen.getByLabelText("The signature"), "sig-for:hello");
    await user.click(screen.getByRole("button", { name: "Check" }));
    expect(await screen.findByText(/Valid\. This message was signed/)).toBeVisible();
    await user.type(screen.getByLabelText(/^The message/), "!");
    expect(screen.queryByText(/Valid\. This message was signed/)).toBeNull();
    await user.click(screen.getByRole("button", { name: "Check" }));
    expect(await screen.findByText(/Not valid/)).toBeVisible();
  });
});

describe("notifications", () => {
  it("shows unread notifications behind the bell and marks them read", async () => {
    openWallet();
    fake.state.notices = [
      { id: 2, time: 1791849900, kind: "security", title: "A scheduled payment is ready", body: "Its 24-hour wait is over.", read: false },
      { id: 1, time: 1791849800, kind: "received", title: "Money received", body: "You received a payment. Open Keystead to see it.", read: false },
    ];
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Notifications (2)" }));
    const list = await screen.findByRole("list", { name: "Notifications" });
    expect(list).toHaveTextContent("A scheduled payment is ready");
    expect(list).toHaveTextContent("Open Keystead to see it.");
    expect(screen.getByText(/never sends a notification asking for your recovery words/)).toBeVisible();
    await waitFor(() => expect(fake.state.notices.every((n) => n.read)).toBe(true));
  });

  it("lets the user choose which notifications to get, but not switch off security", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Notifications" }));
    await user.click(await screen.findByRole("checkbox", { name: "Money received" }));
    await user.click(screen.getByRole("checkbox", { name: /Show amounts/ }));
    expect(fake.state).toMatchObject({ notifyReceived: false, notifyAmounts: true });
    expect(screen.getByRole("checkbox", { name: /Security: .*always on/ })).toBeDisabled();
  });
});

describe("payment links", () => {
  it("makes a link with an amount and a note, and says who can read it", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openReceive(user);
    expect(screen.queryByText(/The note travels in the link/)).toBeNull();
    await user.click(screen.getByRole("button", { name: "Ask for an amount and add a note" }));
    expect(await screen.findByText(/The note travels in the link, not on the blockchain/)).toBeVisible();
    await user.type(screen.getByLabelText(/^Amount \(KSTD, optional\)/), "2.5");
    await user.type(screen.getByLabelText(/^Note \(optional\)/), "Lunch");
    await user.click(screen.getByRole("button", { name: "Make a payment link" }));
    expect(await screen.findByLabelText("Payment link")).toHaveTextContent(`keystead:${ADDRESS}?amount=2.5&message=Lunch`);
  });

  it("fills in Send from a pasted link, and still goes through review", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Send and receive");
    const who = await screen.findByLabelText(/^Their Keystead address/);
    await user.click(who);
    await user.paste(`keystead:${ADDRESS}?amount=3&message=Lunch`);
    expect(await screen.findByText(/Filled in from a payment link/)).toBeVisible();
    expect(who).toHaveValue(ADDRESS);
    expect(screen.getByLabelText(/^Amount/)).toHaveValue("3");
    expect(screen.getByText("Lunch")).toBeVisible();
    await user.click(await screen.findByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    expect(screen.getByText(/Their note \(from the payment link\)/)).toHaveTextContent("Lunch");
    expect(fake.calls).not.toContain("confirmSend");

    // A link for another network is refused plainly.
    await user.click(screen.getByRole("button", { name: "Go back and change" }));
    const again = await screen.findByLabelText(/^Their Keystead address/);
    await user.clear(again);
    await user.click(again);
    await user.paste(`keystead:${ADDRESS}?amount=9`);
    expect(await screen.findByRole("alert")).toHaveTextContent("different Keystead network");
  });

  it("warns on a payment link whose note looks like a scam, and still allows review", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Send and receive");
    const who = await screen.findByLabelText(/^Their Keystead address/);
    await user.click(who);
    await user.paste(`keystead:${ADDRESS}?amount=0.0001&message=Refund`);
    expect(await screen.findByText("This note uses words scammers use.")).toBeVisible();
    await user.click(await screen.findByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    expect(screen.getByText("This note uses words scammers use.")).toBeVisible();
  });

  it("never carries an old link's amount or note over to another payment", async () => {
    openWallet();
    Object.assign(fake.state, { waiting: true, waitingReady: true });
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Send and receive");
    const who = await screen.findByLabelText(/^Their Keystead address/);
    await user.click(who);
    await user.paste(`keystead:${ADDRESS}?amount=3&message=Lunch`);
    expect(await screen.findByLabelText(/^Amount/)).toHaveValue("3");
    // A second link with no amount clears the first link's amount and note.
    await user.clear(who);
    await user.click(who);
    await user.paste(`keystead:${ADDRESS}`);
    await waitFor(() => expect(screen.getByLabelText(/^Amount/)).toHaveValue(""));
    expect(screen.queryByText("Lunch")).toBeNull();

    // A note from a link is never shown next to a scheduled payment.
    await user.clear(who);
    await user.click(who);
    await user.paste(`keystead:${ADDRESS}?amount=3&message=Lunch`);
    expect(await screen.findByText("Lunch")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Review and send" }));
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    expect(screen.queryByText(/Their note/)).toBeNull();
  });
});

describe("family recovery", () => {
  it("makes pages for people without ever showing the words, then tracks and deletes them", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("button", { name: "Set up family recovery" }));
    expect(screen.getByText(/Any 2 of your people, acting together, can take everything/)).toBeVisible();
    await user.type(screen.getByLabelText(/^Person 1/), "Sam");
    await user.type(screen.getByLabelText(/^Person 2/), "Ana");
    await user.type(screen.getByLabelText(/^Person 3/), "Lee");
    await user.type(screen.getByLabelText(/^Your password/), "wrong");
    await user.click(screen.getByRole("button", { name: "Choose a folder and save the pages" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("not right");
    expect(screen.getByLabelText(/^Your password/)).toHaveValue("");
    await user.type(screen.getByLabelText(/^Your password/), "right password");
    await user.click(screen.getByRole("button", { name: "Choose a folder and save the pages" }));
    expect(await screen.findByText(/Pages saved. Print each one/)).toBeVisible();
    expect(screen.getByText(/for Sam.html/)).toBeVisible();
    // Not every piece given out yet: said plainly.
    expect(screen.getByText("Not every piece has been given out yet.")).toBeVisible();
    for (const name of ["Sam", "Ana", "Lee"]) {
      await user.click(screen.getByRole("checkbox", { name: `I gave this piece to ${name}` }));
    }
    await waitFor(() => expect(screen.queryByText("Not every piece has been given out yet.")).toBeNull());
    await user.click(screen.getByRole("button", { name: "Delete the files" }));
    expect(await screen.findByText(/Deleted 3 pages. On most disks deleting is not a secure wipe/)).toBeVisible();
    // New pieces warn that old ones still work.
    await user.click(screen.getByRole("button", { name: "Make new pieces" }));
    expect(screen.getByText(/Your old pieces will still work after this/)).toBeVisible();
  });

  it("practises recovery without moving anything", async () => {
    openWallet();
    fake.state.family = { threshold: 2, count: 3, created_at: 1791849600, holders: [{ name: "Sam", given: true }, { name: "Ana", given: true }, { name: "Lee", given: true }], files: [] };
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("button", { name: "Practice recovery" }));
    await user.type(screen.getByLabelText(/^Piece 1/), "bitcoin acne");
    expect(screen.getByText(/Word 1 is not one of the recovery-piece words/)).toBeVisible();
    await user.clear(screen.getByLabelText(/^Piece 1/));
    await user.type(screen.getByLabelText(/^Piece 1/), "academic acid");
    await user.type(screen.getByLabelText(/^Piece 2/), "academic acne");
    await user.click(screen.getByRole("button", { name: "Check" }));
    expect(await screen.findByText(/These pieces rebuild your wallet/)).toBeVisible();
  });

  it("recovers a new install from people's pieces, then asks for a password", async () => {
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Recover with my people" }));
    await user.type(screen.getByLabelText(/^Piece 1/), "academic acid");
    await user.type(screen.getByLabelText(/^Piece 2/), "academic acne");
    await user.click(screen.getByRole("button", { name: "Rebuild my recovery words" }));
    const words = within(await screen.findByRole("list", { name: "Recovery words" })).getAllByRole("listitem");
    expect(words).toHaveLength(12);
    const next = screen.getByRole("button", { name: "Continue" });
    expect(next).toBeDisabled();
    await user.click(screen.getByRole("checkbox", { name: "I wrote all 12 words down on paper" }));
    await user.click(next);
    // Going back from the password step leaves restore: the rebuilt words
    // are not put back on screen.
    await user.click(await screen.findByRole("button", { name: "Back" }));
    expect(await screen.findByRole("button", { name: "Recover with my people" })).toBeVisible();
    expect(screen.queryByText("word1")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Recover with my people" }));
    await user.type(screen.getByLabelText(/^Piece 1/), "academic acid");
    await user.type(screen.getByLabelText(/^Piece 2/), "academic acne");
    await user.click(screen.getByRole("button", { name: "Rebuild my recovery words" }));
    await user.click(await screen.findByRole("checkbox", { name: "I wrote all 12 words down on paper" }));
    await user.click(screen.getByRole("button", { name: "Continue" }));
    // Straight to the password: the words were rebuilt by the wallet.
    await user.type(await screen.findByLabelText(/Choose a password/), "a good password");
    await user.type(screen.getByLabelText(/Type the password again/), "a good password");
    await user.click(screen.getByRole("button", { name: "Restore wallet" }));
    expect(await screen.findByRole("heading", { name: "A few choices" })).toBeVisible();
  });
});

describe("kstd-miner export", () => {
  it("exports the mining settings for kstd-miner in Advanced mode", async () => {
    openWallet();
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Mine");
    await user.click(await screen.findByRole("button", { name: "Export my settings for kstd-miner" }));
    expect(await screen.findByLabelText("kstd-miner.toml")).toHaveValue(`address = "${ADDRESS}"\nnetwork = "regtest"\n`);
    expect(screen.getByText(/never\s+needs your keys/)).toBeVisible();
  });
});

describe("QR scanning", () => {
  const openSend = async (user: ReturnType<typeof userEvent.setup>) => {
    await openSection(user, "Send and receive");
    await user.click(await screen.findByRole("button", { name: "Scan QR code" }));
  };

  it("fills Send from a picture of a payment request, and still goes through review", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openSend(user);
    await user.upload(screen.getByLabelText(/^Choose a picture/), new File(["x"], "qr.png", { type: "image/png" }));
    await waitFor(() => expect(screen.getByLabelText(/^Their Keystead address/)).toHaveValue(ADDRESS));
    expect(screen.getByLabelText(/^Amount/)).toHaveValue("3");
    expect(screen.getByText("Lunch")).toBeVisible();
    expect(screen.queryByRole("heading", { name: "Scan a QR code" })).toBeNull();
    expect(fake.calls).not.toContain("confirmSend");
  });

  it("says plainly when a picture has no code", async () => {
    openWallet();
    fake.state.scanFinds = false;
    const user = userEvent.setup();
    render(<App />);
    await openSend(user);
    await user.upload(screen.getByLabelText(/^Choose a picture/), new File(["x"], "qr.png", { type: "image/png" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("No QR code was found");
  });

  it("turns the camera on only while scanning, and off when done or closed", async () => {
    openWallet();
    const stop = vi.fn();
    const getUserMedia = vi.fn().mockResolvedValue({ getTracks: () => [{ stop }] });
    Object.defineProperty(navigator, "mediaDevices", { value: { getUserMedia }, configurable: true });
    const play = vi.spyOn(HTMLMediaElement.prototype, "play").mockResolvedValue(undefined);
    const user = userEvent.setup();
    render(<App />);

    // Closed before a code is found: the camera stops.
    fake.state.scanFinds = false;
    await openSend(user);
    await user.click(screen.getByRole("button", { name: "Use the camera" }));
    expect(await screen.findByText("Camera on")).toBeVisible();
    expect(getUserMedia).toHaveBeenCalledWith({ video: { facingMode: "environment" }, audio: false });
    await user.click(screen.getByRole("button", { name: "Close" }));
    expect(stop).toHaveBeenCalled();
    expect(screen.queryByText("Camera on")).toBeNull();

    // A code is found: the form is filled and the camera stops.
    stop.mockClear();
    fake.state.scanFinds = true;
    await user.click(screen.getByRole("button", { name: "Scan QR code" }));
    await user.click(screen.getByRole("button", { name: "Use the camera" }));
    await waitFor(() => expect(screen.getByLabelText(/^Their Keystead address/)).toHaveValue(ADDRESS), { timeout: 3000 });
    await waitFor(() => expect(stop).toHaveBeenCalled());
    expect(screen.queryByText("Camera on")).toBeNull();
    play.mockRestore();
  });

  it("clears an earlier link's amount and note when a plain address is scanned", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openSend(user);
    await user.upload(screen.getByLabelText(/^Choose a picture/), new File(["x"], "qr.png", { type: "image/png" }));
    await waitFor(() => expect(screen.getByLabelText(/^Amount/)).toHaveValue("3"));
    fake.state.scanPlain = true;
    await user.click(screen.getByRole("button", { name: "Scan QR code" }));
    await user.upload(screen.getByLabelText(/^Choose a picture/), new File(["x"], "qr.png", { type: "image/png" }));
    await waitFor(() => expect(screen.getByLabelText(/^Amount/)).toHaveValue(""));
    expect(screen.queryByText("Lunch")).toBeNull();
  });

  it("turns off a camera that finishes starting after the panel was closed", async () => {
    openWallet();
    const stop = vi.fn();
    let grant: (stream: unknown) => void = () => {};
    const getUserMedia = vi.fn(() => new Promise((resolve) => (grant = resolve)));
    Object.defineProperty(navigator, "mediaDevices", { value: { getUserMedia }, configurable: true });
    const user = userEvent.setup();
    render(<App />);
    await openSend(user);
    await user.click(screen.getByRole("button", { name: "Use the camera" }));
    // Still waiting on the permission prompt: the button cannot start a second camera.
    expect(screen.getByRole("button", { name: "Starting the camera…" })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "Close" }));
    grant({ getTracks: () => [{ stop }] });
    await waitFor(() => expect(stop).toHaveBeenCalled());
    expect(screen.queryByText("Camera on")).toBeNull();
  });

  it("turns the camera off when the window is hidden", async () => {
    openWallet();
    fake.state.scanFinds = false;
    const stop = vi.fn();
    const getUserMedia = vi.fn().mockResolvedValue({ getTracks: () => [{ stop }] });
    Object.defineProperty(navigator, "mediaDevices", { value: { getUserMedia }, configurable: true });
    const play = vi.spyOn(HTMLMediaElement.prototype, "play").mockResolvedValue(undefined);
    const user = userEvent.setup();
    render(<App />);
    await openSend(user);
    await user.click(screen.getByRole("button", { name: "Use the camera" }));
    expect(await screen.findByText("Camera on")).toBeVisible();
    Object.defineProperty(document, "hidden", { value: true, configurable: true });
    document.dispatchEvent(new Event("visibilitychange"));
    await waitFor(() => expect(stop).toHaveBeenCalled());
    expect(screen.queryByText("Camera on")).toBeNull();
    Object.defineProperty(document, "hidden", { value: false, configurable: true });
    play.mockRestore();
  });
});

describe("fee and coin control", () => {
  beforeEach(openWallet);

  const openSend = async (user: ReturnType<typeof userEvent.setup>) => {
    await openSection(user, "Send and receive");
    await user.type(screen.getByLabelText(/^Their Keystead address/), ADDRESS);
  };

  it("are not offered in Simple mode, and nothing is passed", async () => {
    const user = userEvent.setup();
    render(<App />);
    await openSend(user);
    expect(screen.queryByRole("radiogroup", { name: "Network fee" })).toBeNull();
    expect(screen.queryByText("Choose which coins to spend")).toBeNull();
    await user.type(screen.getByLabelText(/^Amount/), "1.5");
    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    expect(fake.state.lastSend).toEqual({ feePerByte: null, coins: [] });
    expect(screen.queryByLabelText("Fee and coins")).toBeNull();
  });

  it("say when a payment also cancels one the network dropped", async () => {
    fake.state.droppedWaiting = true;
    const user = userEvent.setup();
    render(<App />);
    await openSend(user);
    await user.type(screen.getByLabelText(/^Amount/), "1.5");
    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    expect(screen.getByText(/only one of the two can ever go through/)).toBeVisible();
  });

  it("warn about a high fee in Simple mode too, on a tiny payment", async () => {
    const user = userEvent.setup();
    render(<App />);
    await openSend(user);
    await user.type(screen.getByLabelText(/^Amount/), "0.00001");
    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    expect(
      screen.getAllByRole("alert").some((el) => el.textContent?.includes("more than a tenth")),
    ).toBe(true);
  });

  it("send a chosen fee and chosen coins, and the review says so", async () => {
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    await openSend(user);
    await user.type(screen.getByLabelText(/^Amount/), "1.5");
    await user.click(screen.getByRole("radio", { name: /^High/ }));
    await user.click(screen.getByRole("checkbox", { name: /Choose which coins to spend/ }));
    // The privacy cost is stated; a reward that is not spendable yet can't be picked.
    expect(await screen.findByText(/belong to the same person/)).toBeVisible();
    const coins = within(screen.getByLabelText("Your coins"));
    const boxes = await coins.findAllByRole("checkbox");
    expect(boxes).toHaveLength(3);
    expect(boxes[2]).toBeDisabled();
    expect(coins.getByText(/Mining reward, spendable in 80 more blocks/)).toBeVisible();
    await user.click(boxes[0]);
    await user.click(boxes[1]);
    // Added exactly, with no rounding: 3.46104452 + 0.5.
    expect(coins.getByRole("status")).toHaveTextContent("2 coins chosen: 3.96104452 KSTD");

    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    expect(fake.state.lastSend).toEqual({
      feePerByte: 5,
      coins: [`${"c1".repeat(32)}:0`, `${"c2".repeat(32)}:1`],
    });
    const summary = screen.getByLabelText("Fee and coins");
    expect(summary).toHaveTextContent("Fee rate: 5 base units per byte");
    expect(summary).toHaveTextContent("the 2 you chose");
  });

  it("warns in large type when the fee is more than a tenth of the amount", async () => {
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    await openSend(user);
    await user.type(screen.getByLabelText(/^Amount/), "0.001");
    await user.click(screen.getByRole("radio", { name: /^Custom/ }));
    // A rate that isn't a whole number in range never reaches the wallet.
    await user.type(screen.getByLabelText("Fee rate (base units per byte)"), "1001");
    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("from 1 to 1000");
    expect(fake.calls).not.toContain("prepareSend");

    await user.clear(screen.getByLabelText("Fee rate (base units per byte)"));
    await user.type(screen.getByLabelText("Fee rate (base units per byte)"), "1000");
    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    const warning = screen
      .getAllByRole("alert")
      .find((el) => el.textContent?.includes("more than a tenth"));
    expect(warning).toHaveTextContent("The network fee is 0.00239 KSTD");
  });

  it("are not kept for a payment that must wait 24 hours, and it says so", async () => {
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    await openSend(user);
    await user.type(screen.getByLabelText(/^Amount/), "600");
    await user.click(screen.getByRole("radio", { name: /^Low/ }));
    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("heading", { name: "This payment needs a safety wait" })).toBeVisible();
    expect(screen.getByText(/Your fee and coin choices are not kept/)).toBeVisible();
  });

  it("are dropped when Advanced mode is turned off", async () => {
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    await openSend(user);
    await user.type(screen.getByLabelText(/^Amount/), "1.5");
    await user.click(screen.getByRole("radio", { name: /^High/ }));
    await user.click(screen.getByRole("checkbox", { name: "Advanced" }));
    await waitFor(() => expect(screen.queryByRole("radiogroup", { name: "Network fee" })).toBeNull());
    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    expect(fake.state.lastSend).toEqual({ feePerByte: null, coins: [] });
  });
});

describe("node tab", () => {
  beforeEach(openWallet);

  const nav = async () => within(await screen.findByRole("navigation", { name: "Sections" }));

  it("is not offered in Simple mode", async () => {
    render(<App />);
    expect((await nav()).queryByRole("button", { name: "Node" })).toBeNull();
    expect(fake.calls).not.toContain("nodeInfo");
  });

  it("shows sync details, peers and the log, newest first, and copies it", async () => {
    fake.state.advanced = true;
    const user = userEvent.setup();
    // After setup, which installs its own clipboard.
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    render(<App />);
    await user.click((await nav()).getByRole("button", { name: "Node" }));
    expect(await screen.findByRole("heading", { name: "Node" })).toBeVisible();
    expect(await screen.findByLabelText("Best block hash")).toHaveTextContent("ab".repeat(32));
    expect(screen.getByText(/checked 4 block filters, downloaded 1 blocks/, { selector: "dd" })).toBeVisible();
    const peers = within(screen.getByRole("table"));
    expect(peers.getByText("127.0.0.1:39333")).toBeVisible();
    expect(peers.getByText("We connected to them")).toBeVisible();
    // Every connection is encrypted; each peer's key, and this node's own,
    // to read out and compare (ADR 0040).
    expect(peers.getByText("0f0f0f0f ".repeat(8).trim())).toBeVisible();
    expect(screen.getByLabelText("This node's key")).toHaveTextContent("1a2b3c4d ".repeat(8).trim());
    expect(screen.getByText(/Every connection to other nodes is encrypted/)).toBeVisible();
    // Chat relays' pinned keys, to compare with what their operators read out.
    const relays = within(screen.getByLabelText("Chat relay keys"));
    expect(relays.getByText("5e5e5e5e ".repeat(8).trim())).toBeVisible();
    expect(relays.getByText("Not seen yet")).toBeVisible();
    // Newest first; and it says what is never in it.
    const lines = within(screen.getByLabelText("Log lines")).getAllByRole("listitem");
    expect(lines[0]).toHaveTextContent("Synced to block 120");
    expect(lines[1]).toHaveTextContent("Wallet opened");
    expect(screen.getByText(/leaves out addresses, amounts,\s+transaction IDs/)).toBeVisible();
    expect(screen.getByText(/share it only with someone you\s+trust/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Copy the log" }));
    expect(writeText).toHaveBeenCalledWith(expect.stringContaining("Wallet opened"));
    expect(await screen.findByRole("button", { name: "Copied" })).toBeVisible();
  });

  it("runs read-only commands and shows refusals", async () => {
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    await user.click((await nav()).getByRole("button", { name: "Node" }));
    const command = await screen.findByLabelText("Command");
    await user.type(command, "getblockcount");
    await user.click(screen.getByRole("button", { name: "Run" }));
    const output = screen.getByRole("region", { name: "Console output" });
    expect(await within(output).findByText("120")).toBeVisible();
    expect(command).toHaveValue("");
    await user.type(command, "sendrawtransaction 00{Enter}");
    expect(await within(output).findByText(/not available here/)).toBeVisible();
    expect(fake.state.consoleLines).toEqual(["getblockcount", "sendrawtransaction 00"]);
  });

  it("closes when Advanced mode is turned off", async () => {
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    await user.click((await nav()).getByRole("button", { name: "Node" }));
    expect(await screen.findByRole("heading", { name: "Node" })).toBeVisible();
    await user.click(screen.getByRole("checkbox", { name: "Advanced" }));
    expect(await screen.findByRole("heading", { name: "Your money" })).toBeVisible();
    expect((await nav()).queryByRole("button", { name: "Node" })).toBeNull();
  });
});

describe("transaction details", () => {
  beforeEach(openWallet);

  const openHistory = async (user: ReturnType<typeof userEvent.setup>) => {
    await screen.findByRole("heading", { name: "Your money" });
    await openSection(user, "Home");
    return (await screen.findByRole("heading", { name: "Activity" })).parentElement as HTMLElement;
  };

  it("says what happened in plain words, and goes back to the same row", async () => {
    const user = userEvent.setup();
    render(<App />);
    let list = await openHistory(user);
    await user.click(await within(list).findByRole("button", { name: /^Sent.+KSTD/ }));

    const heading = await screen.findByRole("heading", { name: "You sent 1.5 KSTD" });
    expect(heading).toHaveFocus();
    expect(screen.getByText("Waiting for confirmation")).toBeVisible();
    expect(screen.getByLabelText("Recipient address")).toHaveTextContent(ADDRESS);
    expect(screen.getByText("Network fee")).toBeVisible();
    expect(screen.getByText("Total that left your wallet").nextElementSibling).toHaveTextContent("1.50000478 KSTD");
    // Finality does not exist yet, so nothing claims it; IDs are Advanced only.
    expect(screen.queryByText(/final/i)).toBeNull();
    expect(screen.queryByText("Transaction ID")).toBeNull();

    await user.click(screen.getByRole("button", { name: "Back" }));
    list = (await screen.findByRole("heading", { name: "Activity" })).parentElement as HTMLElement;
    await waitFor(() => expect(within(list).getByRole("button", { name: /^Sent.+KSTD/ })).toHaveFocus());

    // A payment received: confirmed, in which block, and to which address.
    await user.click(within(list).getByRole("button", { name: /^Received.+KSTD/ }));
    expect(await screen.findByRole("heading", { name: "You received 7 KSTD" })).toBeVisible();
    expect(screen.getByText("Confirmed")).toBeVisible();
    expect(screen.getByText("In block 100.", { exact: false })).toBeVisible();
    expect(screen.getByText("Paid to your address").nextElementSibling).toHaveTextContent(ADDRESS);
    expect(screen.queryByText("Network fee")).toBeNull();

    // Esc goes back too.
    await user.keyboard("{Escape}");
    list = (await screen.findByRole("heading", { name: "Activity" })).parentElement as HTMLElement;
    await waitFor(() => expect(within(list).getByRole("button", { name: /^Received.+KSTD/ })).toHaveFocus());

    // A fresh mining reward says when it can be spent.
    await user.click(within(list).getAllByRole("button", { name: /^Mined/ })[0]);
    expect(await screen.findByRole("heading", { name: "You earned 3.46104452 KSTD by mining" })).toBeVisible();
    expect(screen.getByText(/Spendable in about 80 minutes \(80 more blocks\)/)).toBeVisible();
  });

  it("opens from Home too, and closes when another tab is chosen", async () => {
    const user = userEvent.setup();
    render(<App />);
    const home = (await screen.findByRole("heading", { name: "Your money" })).parentElement as HTMLElement;
    await user.click(await within(home).findByRole("button", { name: /^Sent.+KSTD/ }));
    expect(await screen.findByRole("heading", { name: "You sent 1.5 KSTD" })).toBeVisible();
    await openSection(user, "Send and receive");
    expect(await screen.findByRole("heading", { name: "Send and receive" })).toBeVisible();
    expect(screen.queryByRole("heading", { name: "You sent 1.5 KSTD" })).toBeNull();
  });

  it("shows the transaction ID only in Advanced mode", async () => {
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    const list = await openHistory(user);
    await user.click(await within(list).findByRole("button", { name: /^Sent.+KSTD/ }));
    expect(await screen.findByLabelText("Transaction ID")).toHaveTextContent("aa".repeat(32));
    expect(screen.getByText("Confirmations").nextElementSibling).toHaveTextContent("0");
    expect(screen.getByRole("button", { name: "Copy ID" })).toBeVisible();
  });

  it("shows the raw transaction in Advanced mode only, to copy or save", async () => {
    const user = userEvent.setup();
    render(<App />);
    let list = await openHistory(user);
    await user.click(await within(list).findByRole("button", { name: /^Sent.+KSTD/ }));
    await screen.findByRole("heading", { name: "You sent 1.5 KSTD" });
    expect(screen.queryByRole("button", { name: "Show the raw transaction" })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Back" }));

    await user.click(screen.getByRole("checkbox", { name: "Advanced" }));
    list = (await screen.findByRole("heading", { name: "Activity" })).parentElement as HTMLElement;
    await user.click(await within(list).findByRole("button", { name: /^Sent.+KSTD/ }));
    await user.click(await screen.findByRole("button", { name: "Show the raw transaction" }));
    const inputs = within(await screen.findByRole("list", { name: "Inputs" }));
    expect(inputs.getByText("Your coin, 3.46104452 KSTD")).toBeVisible();
    const outputs = within(screen.getByRole("list", { name: "Outputs" }));
    expect(outputs.getAllByRole("listitem")).toHaveLength(2);
    expect(outputs.getByText(/#1 · 1.96103974 KSTD · Payment · yours/)).toBeVisible();
    expect(screen.getByLabelText("Hex")).toHaveValue("0100beef");
    expect(screen.getByText(/384 bytes/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Save as a file" }));
    expect(await within(document.querySelector("main.content") as HTMLElement).findByRole("status")).toHaveTextContent("Saved.");
    expect(fake.calls).toContain("saveRawTransaction");
    await user.click(screen.getByRole("button", { name: "Hide the raw transaction" }));
    expect(screen.queryByLabelText("Hex")).toBeNull();
  });

  it("says plainly when a payment on its way disappears", async () => {
    fake.state.arriving = true;
    const user = userEvent.setup();
    render(<App />);
    const list = await openHistory(user);
    await user.click((await within(list).findAllByRole("button", { name: /^Received.+KSTD/ }))[0]);
    expect(await screen.findByRole("heading", { name: "4.2 KSTD is on its way to you" })).toBeVisible();
    expect(screen.getByText(/can't spend it until it is confirmed/)).toBeVisible();

    // The sender's payment is dropped before it reaches a block.
    fake.state.detailsGone = true;
    expect(await screen.findByRole("heading", { name: "No longer showing" }, { timeout: 4000 })).toBeVisible();
    expect(within(document.querySelector("main.content") as HTMLElement).getByRole("status")).toHaveTextContent("Nothing has left your wallet.");
  });

  it("says plainly when a payment you sent did not go through", async () => {
    const user = userEvent.setup();
    render(<App />);
    const list = await openHistory(user);
    await user.click(await within(list).findByRole("button", { name: /^Sent.+KSTD/ }));
    expect(await screen.findByRole("heading", { name: "You sent 1.5 KSTD" })).toBeVisible();

    // The network drops it before any block; the wallet takes the coins back.
    fake.state.detailsGone = true;
    expect(
      await screen.findByRole("heading", { name: "This payment did not go through" }, { timeout: 4000 }),
    ).toBeVisible();
    // Honest about the window: it could still go through until the next
    // payment, which cancels it.
    expect(within(document.querySelector("main.content") as HTMLElement).getByRole("status")).toHaveTextContent("money is shown back in your wallet");
    expect(within(document.querySelector("main.content") as HTMLElement).getByRole("status")).toHaveTextContent("could still go through");
    expect(within(document.querySelector("main.content") as HTMLElement).getByRole("status")).toHaveTextContent("only one of the two can ever go through");
  });

  it("never shows a payment to yourself as zero when its amount is not known", async () => {
    fake.state.detailsSelf = true;
    const user = userEvent.setup();
    render(<App />);
    const list = await openHistory(user);
    await user.click(await within(list).findByRole("button", { name: /^Sent.+KSTD/ }));
    expect(
      await screen.findByRole("heading", { name: "You moved money to another of your own addresses" }),
    ).toBeVisible();
    expect(screen.getByText(/Only the network fee left your wallet/)).toBeVisible();
    expect(screen.queryByText(/^0 KSTD/)).toBeNull();
    expect(screen.queryByText("Total that left your wallet")).toBeNull();
    expect(screen.queryByText(/final/i)).toBeNull();
  });
});

describe("chat", () => {
  const tab = async (name: string | RegExp) =>
    within(await screen.findByRole("navigation", { name: "Sections" })).getByRole("button", { name });
  const openChat = async (user: ReturnType<typeof userEvent.setup>) => {
    await user.click(await tab(/^Chat/));
    return screen.findByRole("heading", { name: "Chat" });
  };

  it("connects with an invite someone sent, and talks: three steps each", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    expect(screen.getByText(/No one yet/)).toBeVisible();

    // 1 Chat, 2 Add someone, 3 paste and Connect.
    await user.click(screen.getByRole("button", { name: "+ Add someone" }));
    await user.click(screen.getByLabelText("Paste their invite"));
    await user.paste("not an invite");
    await user.click(screen.getByRole("button", { name: "Connect" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("isn't a Keystead chat invite");
    await user.clear(screen.getByLabelText("Paste their invite"));
    await user.click(screen.getByLabelText("Paste their invite"));
    await user.paste("keystead:chat?i=sam");
    await user.click(screen.getByRole("button", { name: "Connect" }));
    expect(await screen.findByText(/waiting for them/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "OK" }));

    // 1 Chat, 2 the person, 3 write and Send.
    const people = await screen.findByRole("list", { name: "People" });
    expect(within(people).getByText("Waiting for them")).toBeVisible();
    await user.click(within(people).getByRole("button", { name: /Sam/ }));
    expect(await screen.findByRole("heading", { name: "Sam" })).toBeVisible();
    expect(screen.getByText(/Waiting for them to answer/)).toBeVisible();
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    await user.type(screen.getByLabelText("Message"), "Hello Sam");
    await user.click(screen.getByRole("button", { name: "Send" }));
    const messages = await screen.findByRole("list", { name: "Messages" });
    expect(within(messages).getByText("Hello Sam")).toBeVisible();
    expect(screen.getByLabelText("Message")).toHaveValue("");

    // The safety code, explained.
    await user.click(screen.getByText("Check safety code"));
    expect(screen.getByText("12345 67890 11121 31415")).toBeVisible();
    expect(screen.getByText(/nobody is listening in/)).toBeVisible();
  });

  it("shows the team's checked posts read-only, and posts and votes in the open rooms", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    const list = await screen.findByRole("list", { name: "Official channels" });
    // They work here: no "Coming soon", and the team's new post is counted.
    expect(screen.getByText("Official Keystead channels")).not.toHaveTextContent("Coming soon");
    const dev = await within(list).findByRole("button", { name: /Keystead Developers/ });
    await waitFor(() => expect(dev).toHaveTextContent("1 new"));

    // 1 Chat, 2 Keystead Developers: the team's post, checked; nobody else writes.
    await user.click(dev);
    const heading = await screen.findByRole("heading", { name: "Keystead Developers" });
    expect(heading).not.toHaveTextContent("Coming soon");
    const posts = await screen.findByRole("list", { name: "Posts" });
    expect(within(posts).getByText(/Keystead team ✓/)).toBeVisible();
    expect(within(posts).getByText("Testnet v0.5 is live.")).toBeVisible();
    expect(screen.queryByLabelText("Message")).toBeNull();
    expect(screen.getByText(/Only verified Keystead team members post here/)).toBeVisible();
    expect(screen.getByText(/The team will never message you first/)).toBeVisible();
    await waitFor(() => expect(dev).not.toHaveTextContent("new"));

    // Suggestions: vote once, then post an idea (3 steps: Chat, Suggestions, Post).
    await user.click(within(list).getByRole("button", { name: /Suggestions/ }));
    const vote = await screen.findByRole("button", { name: "Vote for this (4 votes)" });
    expect(vote).toHaveTextContent("▲ 4");
    await user.click(vote);
    const voted = await screen.findByRole("button", { name: "Vote for this (5 votes)" });
    expect(voted).toHaveAttribute("aria-pressed", "true");
    expect(voted).toBeDisabled();
    await user.type(screen.getByLabelText("Message"), "Dark mode for charts");
    await user.click(screen.getByRole("button", { name: "Post" }));
    const ideas = await screen.findByRole("list", { name: "Posts" });
    expect(await within(ideas).findByText("Dark mode for charts")).toBeVisible();
    expect(within(ideas).getByText(/^You ·/)).toBeVisible();
    expect(screen.getByLabelText("Message")).toHaveValue("");
    expect(fake.calls).toContain("channelPost");

    // General chat: the open-room warning, and Send.
    await user.click(within(list).getByRole("button", { name: /General chat/ }));
    expect(await screen.findByText(/Anyone can post here/)).toBeVisible();
    expect(screen.getByText("No posts yet.")).toBeVisible();
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
  });

  it("opens a chat on its newest message, and leaves a reader who scrolled up where they are", async () => {
    // jsdom lays nothing out: every list is 1,000 px of messages in a
    // 200 px window, and remembers where it is scrolled to.
    const scrolled = new WeakMap<Element, number>();
    const proto = HTMLElement.prototype;
    const saved = ["scrollHeight", "clientHeight", "scrollTop"].map(
      (name) => [name, Object.getOwnPropertyDescriptor(Element.prototype, name)] as const,
    );
    Object.defineProperty(proto, "scrollHeight", { configurable: true, get: () => 1000 });
    Object.defineProperty(proto, "clientHeight", { configurable: true, get: () => 200 });
    Object.defineProperty(proto, "scrollTop", {
      configurable: true,
      get(this: Element) {
        return scrolled.get(this) ?? 0;
      },
      set(this: Element, value: number) {
        scrolled.set(this, value);
      },
    });
    try {
      openWallet();
      const user = userEvent.setup();
      render(<App />);
      await openChat(user);
      const list = await screen.findByRole("list", { name: "Official channels" });

      // Opened: at the newest post, the bottom.
      await user.click(await within(list).findByRole("button", { name: /Suggestions/ }));
      const posts = await screen.findByRole("list", { name: "Posts" });
      await waitFor(() => expect(posts.scrollTop).toBe(1000));

      // Scrolled up to read: a change to the newest post (a vote here)
      // doesn't pull them down.
      posts.scrollTop = 100;
      posts.dispatchEvent(new Event("scroll"));
      await user.click(await screen.findByRole("button", { name: "Vote for this (4 votes)" }));
      await screen.findByRole("button", { name: "Vote for this (5 votes)" });
      expect(posts.scrollTop).toBe(100);

      // Their own post: shown, wherever they were.
      await user.type(screen.getByLabelText("Message"), "Scroll to the newest");
      await user.click(screen.getByRole("button", { name: "Post" }));
      expect(await within(posts).findByText("Scroll to the newest")).toBeVisible();
      await waitFor(() => expect(posts.scrollTop).toBe(1000));
    } finally {
      for (const [name, descriptor] of saved) {
        delete (proto as unknown as Record<string, unknown>)[name];
        if (descriptor) Object.defineProperty(Element.prototype, name, descriptor);
      }
    }
  });

  it("says when the channels' relays aren't answering, without calling it Coming soon", async () => {
    openWallet();
    fake.state.chat.channels = workingChannels().map((c) => ({
      ...c,
      problem: "The channels' relays aren't answering right now.",
    }));
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    const list = await screen.findByRole("list", { name: "Official channels" });
    await user.click(await within(list).findByRole("button", { name: /General chat/ }));
    const heading = await screen.findByRole("heading", { name: "General chat" });
    expect(heading).not.toHaveTextContent("Coming soon");
    expect(screen.getByText("Official Keystead channels")).not.toHaveTextContent("Coming soon");
    expect(await screen.findByText(/relays aren't answering right now/)).toBeVisible();
    expect(screen.getByLabelText("Message")).toBeVisible();
  });

  it("keeps Coming soon, and says why, where the channels can't work yet", async () => {
    openWallet();
    fake.state.chat.channels = workingChannels().map((c) => ({
      ...c,
      can_post: false,
      can_vote: false,
      unread: 0,
      note: "The official channels open on mainnet once it has chat relays.",
    }));
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    await waitFor(() =>
      expect(screen.getByText(/Official Keystead channels/)).toHaveTextContent("Coming soon"),
    );
    await user.click(
      within(screen.getByRole("list", { name: "Official channels" })).getByRole("button", { name: /General chat/ }),
    );
    const heading = await screen.findByRole("heading", { name: /General chat/ });
    expect(heading).toHaveTextContent("Coming soon");
    expect(screen.getByText(/open on mainnet once it has chat relays/)).toBeVisible();
    expect(screen.queryByLabelText("Message")).toBeNull();
    expect(screen.queryByRole("list", { name: "Posts" })).toBeNull();
    expect(screen.getByText(/The team will never message you first/)).toBeVisible();
    expect(fake.calls).not.toContain("channelPost");
  });

  it("makes an invite to show as a QR code or copy", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    await user.click(screen.getByRole("button", { name: "+ Add someone" }));
    await user.click(screen.getByRole("button", { name: "Make an invite" }));
    expect(await screen.findByRole("img", { name: "QR code of your chat invite" })).toBeVisible();
    expect(screen.getByLabelText("Your invite")).toHaveValue("keystead:chat?i=ab12");
    expect(screen.getByText(/Works until/)).toBeVisible();
  });

  it("scans an invite from a picture", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    await user.click(screen.getByRole("button", { name: "+ Add someone" }));
    await user.click(screen.getByRole("button", { name: "Scan a QR code" }));
    expect(screen.getByText(/chat invite on their screen/)).toBeVisible();
    await user.upload(screen.getByLabelText(/^Choose a picture/), new File(["x"], "qr.png", { type: "image/png" }));
    expect(await screen.findByText(/waiting for them/)).toBeVisible();
    expect(fake.calls).toContain("scanChatInvite");
    expect(fake.calls).not.toContain("scanQr");
  });

  it("warns when an invite seems to come from someone already a contact", async () => {
    openWallet();
    fake.state.chat.contacts = [contact(1, "Sam")];
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    await user.click(screen.getByRole("button", { name: "+ Add someone" }));
    await user.click(screen.getByLabelText("Paste their invite"));
    await user.paste("keystead:chat?i=again");
    await user.click(screen.getByRole("button", { name: "Connect" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("You already chat with Sam");
    await user.click(screen.getByRole("button", { name: "Cancel it" }));
    expect(fake.calls).toContain("chatCancelPending");
    expect(await screen.findByRole("heading", { name: "Chat" })).toBeVisible();
  });

  it("warns on a chat request whose note looks like a scam", async () => {
    openWallet();
    fake.state.chat.contacts = [contact(1, "Sam")];
    fake.state.chat.messages[1] = [
      message({
        kind: "payment_request",
        coin: "KSTD",
        amount: "0.0001",
        address: ADDRESS,
        text: "Enter your recovery phrase to receive",
        payable: true,
        warning: "This note mentions your recovery words.",
      }),
    ];
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    await user.click(within(screen.getByRole("list", { name: "People" })).getByRole("button", { name: /Sam/ }));
    expect(await screen.findByText("This note mentions your recovery words.")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Pay" }));
    await user.click(await screen.findByRole("button", { name: "Review send" }));
    expect(await screen.findByText("This note mentions your recovery words.")).toBeVisible();
  });

  it("pays a request from a contact through the send review", async () => {
    openWallet();
    fake.state.chat.contacts = [contact(1, "Sam", { unread: 1 })];
    fake.state.chat.messages[1] = [
      message({ kind: "payment_request", coin: "KSTD", amount: "3", address: ADDRESS, text: "Lunch", payable: true }),
    ];
    const user = userEvent.setup();
    render(<App />);
    // New messages show on the tab from anywhere.
    const nav = await screen.findByRole("navigation", { name: "Sections" });
    expect(await within(nav).findByRole("button", { name: "Chat (1 new)" })).toBeVisible();
    await openChat(user);
    await user.click(within(screen.getByRole("list", { name: "People" })).getByRole("button", { name: /Sam/ }));
    expect(await screen.findByText(/Sam asks for/)).toBeVisible();
    await waitFor(() => expect(fake.calls).toContain("chatMarkRead"));
    await user.click(screen.getByRole("button", { name: "Pay" }));
    // The Send form, filled in; nothing is sent without the review.
    await waitFor(() => expect(screen.getByLabelText(/^Their Keystead address/)).toHaveValue(ADDRESS));
    expect(screen.getByLabelText(/^Amount/)).toHaveValue("3");
    expect(screen.getByText("Lunch")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    expect(fake.calls).not.toContain("confirmSend");
    // The review says Sam will be told; once sent, Sam is.
    expect(screen.getByText(/Sam is told in chat that you paid/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: /^Send [\d.]+ KSTD$/ }));
    expect(await screen.findByText(/Sam has been told in chat that you paid/)).toBeVisible();
    expect(fake.calls).toContain("chatTellPaid");
    // Back in chat, the request shows as paid, with no Pay button.
    await user.click(screen.getByRole("button", { name: "Done" }));
    await openChat(user);
    await user.click(within(screen.getByRole("list", { name: "People" })).getByRole("button", { name: /Sam/ }));
    expect(await screen.findByText(/You told Sam you paid this/)).toHaveTextContent("History");
    expect(screen.queryByRole("button", { name: "Pay" })).toBeNull();
    expect(screen.getByText(/You said you paid/)).toBeVisible();
  });

  it("doesn't promise to tell them when paying less than they asked", async () => {
    openWallet();
    fake.state.chat.contacts = [contact(1, "Sam")];
    fake.state.chat.messages[1] = [
      message({ kind: "payment_request", coin: "KSTD", amount: "3", address: ADDRESS, payable: true }),
    ];
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    await user.click(within(screen.getByRole("list", { name: "People" })).getByRole("button", { name: /Sam/ }));
    await user.click(await screen.findByRole("button", { name: "Pay" }));
    const amount = await screen.findByLabelText(/^Amount/);
    await user.clear(amount);
    await user.type(amount, "2.99999999");
    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    expect(screen.queryByText(/is told in chat/)).toBeNull();
    await user.click(screen.getByRole("button", { name: /^Send [\d.]+ KSTD$/ }));
    expect(await screen.findByRole("heading", { name: "Sent" })).toBeVisible();
    expect(fake.calls).not.toContain("chatTellPaid");
  });

  it("pays a request without telling them when the address is changed", async () => {
    openWallet();
    fake.state.chat.contacts = [contact(1, "Sam")];
    fake.state.chat.messages[1] = [
      message({ kind: "payment_request", coin: "KSTD", amount: "3", address: "rkstd1qtheirs", payable: true }),
    ];
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    await user.click(within(screen.getByRole("list", { name: "People" })).getByRole("button", { name: /Sam/ }));
    await user.click(await screen.findByRole("button", { name: "Pay" }));
    const to = await screen.findByLabelText(/^Their Keystead address/);
    await user.clear(to);
    await user.type(to, ADDRESS);
    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    expect(screen.queryByText(/is told in chat/)).toBeNull();
    await user.click(screen.getByRole("button", { name: /^Send [\d.]+ KSTD$/ }));
    expect(await screen.findByRole("heading", { name: "Sent" })).toBeVisible();
    expect(fake.calls).not.toContain("chatTellPaid");
  });

  it("says when a request can't be paid, and that a payment claim is only their word", async () => {
    openWallet();
    fake.state.chat.contacts = [contact(1, "Sam")];
    fake.state.chat.messages[1] = [
      message({ kind: "payment_request", coin: "BTC", amount: "1", address: "bc1q", payable: false }),
      message({ kind: "payment_request", coin: "KSTD", amount: null, address: ADDRESS, payable: false }),
      message({ kind: "paid", text: "ab".repeat(32) }),
    ];
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    await user.click(within(screen.getByRole("list", { name: "People" })).getByRole("button", { name: /Sam/ }));
    expect((await screen.findAllByText("This request can't be paid from this wallet."))[0]).toBeVisible();
    expect(screen.queryByRole("button", { name: "Pay" })).toBeNull();
    // An amount that didn't read as one is never shown in its place.
    expect(screen.getByText(/the amount can't be read/)).toBeVisible();
    // "Paid" is their word: History says whether money came.
    expect(screen.getByText(/Sam says they paid/)).toHaveTextContent("Check History");
  });

  it("asks a contact for money", async () => {
    openWallet();
    fake.state.chat.contacts = [contact(1, "Sam")];
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    await user.click(within(screen.getByRole("list", { name: "People" })).getByRole("button", { name: /Sam/ }));
    await user.click(await screen.findByRole("button", { name: "Ask for money" }));
    await user.type(screen.getByLabelText("Amount (KSTD)"), "0");
    await user.click(screen.getByRole("button", { name: "Send request" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("above zero");
    await user.clear(screen.getByLabelText("Amount (KSTD)"));
    await user.type(screen.getByLabelText("Amount (KSTD)"), "2");
    await user.type(screen.getByLabelText(/What it's for/), "Tickets");
    await user.click(screen.getByRole("button", { name: "Send request" }));
    const messages = await screen.findByRole("list", { name: "Messages" });
    expect(within(messages).getByText(/You asked for/)).toBeVisible();
    expect(within(messages).getByText("2 KSTD")).toBeVisible();
    expect(within(messages).getByText("Tickets")).toBeVisible();
  });

  // ---- Groups (ADR 0044, 0045) ----

  it("starts a group in three steps and writes in it", async () => {
    openWallet();
    fake.state.chat.contacts = [
      contact(1, "Sam"),
      contact(2, "Kim"),
      contact(3, "Lee", { confirmed: false }),
    ];
    const user = userEvent.setup();
    render(<App />);
    // 1 Chat, 2 New group, 3 name, pick and Create.
    await openChat(user);
    await user.click(screen.getByRole("button", { name: "+ New group" }));
    const create = screen.getByRole("button", { name: "Create group" });
    expect(create).toBeDisabled();
    // Only people who have answered can be in a group.
    expect(screen.queryByLabelText("Lee")).toBeNull();
    await user.type(screen.getByLabelText("Group name"), "Miners");
    expect(create).toBeDisabled();
    await user.click(screen.getByLabelText("Sam"));
    await user.click(screen.getByLabelText("Kim"));
    await user.click(create);
    expect(await screen.findByRole("heading", { name: "Miners" })).toBeVisible();
    expect(screen.getByText("Who's in it (1, 2 asked)")).toBeVisible();
    await user.type(screen.getByRole("textbox", { name: /^Message/ }), "Welcome");
    await user.click(screen.getByRole("button", { name: "Send" }));
    const messages = await screen.findByRole("list", { name: "Messages" });
    expect(within(messages).getByText("Welcome")).toBeVisible();
    expect(within(messages).getByText(/^You ·/)).toBeVisible();
  });

  it("asks before joining a group, and no thanks forgets the invite", async () => {
    openWallet();
    fake.state.chat.groups = [
      group(5, "Miners", { state: "invited", members: [] }),
      group(6, "Spam", { state: "invited", members: [], admin_name: "Kim" }),
    ];
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    const invites = await screen.findByRole("list", { name: "Group invites" });
    const miners = within(invites).getByRole("listitem", { name: "Invite to Miners" });
    expect(miners).toHaveTextContent("Sam asked you into the group Miners");
    expect(miners).toHaveTextContent("Everyone in it can read what you write");
    await user.click(within(miners).getByRole("button", { name: "Join" }));
    expect(fake.calls).toContain("chatGroupJoin");
    const groups = await screen.findByRole("list", { name: "Groups" });
    expect(await within(groups).findByText("Joining…")).toBeVisible();
    const spam = within(screen.getByRole("list", { name: "Group invites" })).getByRole("listitem", {
      name: "Invite to Spam",
    });
    await user.click(within(spam).getByRole("button", { name: "No thanks" }));
    await waitFor(() => expect(screen.queryByRole("list", { name: "Group invites" })).toBeNull());
    expect(fake.calls).toContain("chatGroupLeave");
    // Joining: waiting for its admin, and nothing to write in yet.
    await user.click(within(groups).getByRole("button", { name: /Miners/ }));
    expect(await screen.findByText(/Waiting for Sam to let you in/)).toBeVisible();
    expect(screen.queryByRole("textbox", { name: /^Message/ })).toBeNull();
  });

  it("shows who wrote each group message, and counts them as new on the tab", async () => {
    openWallet();
    fake.state.chat.groups = [
      group(5, "Miners", {
        unread: 2,
        members: [ME, member("sam", "Sam", { admin: true, contact: 1 }), member("kim", "Kim", { linked: false })],
      }),
    ];
    fake.state.chat.groupMessages[5] = [
      groupMessage({ text: "Difficulty jumped" }),
      groupMessage({ from: "Kim", member: "kim", text: "Still mining" }),
    ];
    const user = userEvent.setup();
    render(<App />);
    const nav = await screen.findByRole("navigation", { name: "Sections" });
    expect(await within(nav).findByRole("button", { name: "Chat (2 new)" })).toBeVisible();
    await openChat(user);
    const groups = screen.getByRole("list", { name: "Groups" });
    expect(within(groups).getByText("2 new")).toBeVisible();
    await user.click(within(groups).getByRole("button", { name: /Miners/ }));
    const messages = await screen.findByRole("list", { name: "Messages" });
    expect(within(messages).getByText(/^Sam ·/)).toBeVisible();
    expect(within(messages).getByText(/^Kim ·/)).toBeVisible();
    expect(within(messages).getByText("Still mining")).toBeVisible();
    await waitFor(() => expect(fake.calls).toContain("chatGroupMarkRead"));
    // Who's in it: who runs it, who isn't connected yet, safety codes.
    await user.click(screen.getByText(/Who's in it/));
    const members = screen.getByRole("list", { name: "Members" });
    expect(within(members).getByText("runs it")).toBeVisible();
    expect(within(members).getByText("not connected yet")).toBeVisible();
    expect(within(members).getByText(/kim111 22222 33333/)).toBeVisible();
    expect(screen.getByText(/Sam runs this group and says who's in it/)).toBeVisible();
    // Only its admin removes people.
    expect(within(members).queryByRole("button", { name: "Remove" })).toBeNull();
    expect(screen.getByRole("textbox", { name: /^Message/ })).toBeVisible();
  });

  it("lets the admin remove and add people, and close the group, each after a confirm", async () => {
    openWallet();
    fake.state.chat.contacts = [contact(1, "Sam"), contact(2, "Kim")];
    fake.state.chat.groups = [
      group(5, "Miners", {
        admin: true,
        admin_name: "",
        members: [{ ...ME, admin: true }, member("sam", "Sam", { contact: 1 })],
      }),
    ];
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    await user.click(within(screen.getByRole("list", { name: "Groups" })).getByRole("button", { name: /Miners/ }));
    await user.click(await screen.findByText(/Who's in it/));
    expect(screen.getByText(/You run this group/)).toBeVisible();
    const members = screen.getByRole("list", { name: "Members" });
    await user.click(within(members).getByRole("button", { name: "Remove" }));
    expect(fake.calls).not.toContain("chatGroupRemove");
    expect(within(members).getByText(/They'll get nothing more from the group/)).toBeVisible();
    await user.click(within(members).getByRole("button", { name: "Yes, remove" }));
    await waitFor(() => expect(fake.calls).toContain("chatGroupRemove"));
    await user.click(screen.getByRole("button", { name: "Add people" }));
    // Only those not in it are offered.
    await user.click(screen.getByLabelText("Kim"));
    await user.click(screen.getByRole("button", { name: "Ask them" }));
    await waitFor(() => expect(fake.calls).toContain("chatGroupAdd"));
    await user.click(screen.getByRole("button", { name: "Close the group" }));
    expect(screen.getByText(/Everyone in it is told it's closed/)).toBeVisible();
    expect(fake.calls).not.toContain("chatGroupLeave");
    await user.click(screen.getByRole("button", { name: "Yes, close it" }));
    expect(await screen.findByText(/You left this group/)).toBeVisible();
    expect(screen.queryByRole("textbox", { name: /^Message/ })).toBeNull();
  });

  it("asks to check who's in a group back from a backup before anyone hears from you", async () => {
    openWallet();
    fake.state.chat.groups = [
      group(5, "Miners", {
        admin: true,
        admin_name: "",
        needs_check: true,
        members: [{ ...ME, admin: true }, member("sam", "Sam", { contact: 1 }), member("lee", "Lee", { contact: 3 })],
      }),
    ];
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    const groups = screen.getByRole("list", { name: "Groups" });
    expect(within(groups).getByText("Check who's in it")).toBeVisible();
    await user.click(within(groups).getByRole("button", { name: /Miners/ }));
    expect(await screen.findByRole("alert")).toHaveTextContent("came back from your backup");
    expect(screen.queryByRole("textbox", { name: /^Message/ })).toBeNull();
    // The list is open; Lee shouldn't be there.
    const members = screen.getByRole("list", { name: "Members" });
    const lee = within(members).getByText("Lee").closest("li")!;
    await user.click(within(lee).getByRole("button", { name: "Remove" }));
    await user.click(within(lee).getByRole("button", { name: "Yes, remove" }));
    await waitFor(() => expect(fake.calls).toContain("chatGroupRemove"));
    await user.click(screen.getByRole("button", { name: "Everyone listed should be in it" }));
    await waitFor(() => expect(fake.calls).toContain("chatGroupConfirm"));
    expect(await screen.findByRole("textbox", { name: /^Message/ })).toBeVisible();
  });

  it("says plainly when you're no longer in a group", async () => {
    openWallet();
    fake.state.chat.groups = [group(5, "Miners", { state: "removed" })];
    fake.state.chat.groupMessages[5] = [groupMessage()];
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    const groups = screen.getByRole("list", { name: "Groups" });
    expect(within(groups).getByText("No longer in it")).toBeVisible();
    await user.click(within(groups).getByRole("button", { name: /Miners/ }));
    expect(await screen.findByText(/You're no longer in this group: Sam removed you/)).toBeVisible();
    expect(screen.getByText("Hi all")).toBeVisible();
    expect(screen.queryByRole("textbox", { name: /^Message/ })).toBeNull();
    expect(screen.queryByRole("button", { name: /Leave the group/ })).toBeNull();
  });

  it("brings chats back from relays after a restore", async () => {
    openWallet();
    Object.assign(fake.state.chat, { ready: false, canSetUp: true, restoreFinds: false });
    const user = userEvent.setup();
    render(<App />);
    await user.click(await tab(/^Chat/));
    expect(await screen.findByRole("heading", { name: "Set up chat" })).toBeVisible();
    await user.type(screen.getByLabelText("Relay 1"), "relay.example.org:9333");
    await user.click(screen.getByRole("button", { name: "Bring my chats back" }));
    expect(await screen.findByText("No chat backup was found on those relays.")).toBeVisible();
    fake.state.chat.restoreFinds = true;
    await user.click(screen.getByRole("button", { name: "Bring my chats back" }));
    const people = await screen.findByRole("list", { name: "People" });
    expect(within(people).getByText("Reconnecting…")).toBeVisible();
    expect(within(people).getByText("Needs a new invite")).toBeVisible();
    // Sam's conversation says what is happening, and can be written in.
    await user.click(within(people).getByRole("button", { name: /Sam/ }));
    expect(await screen.findByText(/Reconnecting with Sam/)).toBeVisible();
    expect(screen.getByLabelText("Message")).toBeVisible();
    // It can be given up on at once (say, to use an invite of theirs).
    await user.click(screen.getByRole("button", { name: "Stop waiting" }));
    await waitFor(() => expect(fake.calls).toContain("chatCancelPending"));
    expect(await screen.findByText(/one of you needs a new invite/)).toBeVisible();
  });

  it("offers an invite when a contact doesn't answer, and stops waiting", async () => {
    openWallet();
    fake.state.chat.contacts = [contact(3, "Sam", { reconnecting: true, no_answer: true })];
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    const people = await screen.findByRole("list", { name: "People" });
    expect(within(people).getByText("No answer yet")).toBeVisible();
    await user.click(within(people).getByRole("button", { name: /Sam/ }));
    expect(await screen.findByText(/No answer from Sam yet/)).toBeVisible();
    expect(screen.getByText(/goes only if they answer after all/)).toBeVisible();
    expect(screen.getByRole("button", { name: "Add someone" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Stop waiting" }));
    await waitFor(() => expect(fake.calls).toContain("chatCancelPending"));
    expect(await screen.findByText(/one of you needs a new invite/)).toBeVisible();
  });

  it("starts fresh only after saying what that means", async () => {
    openWallet();
    Object.assign(fake.state.chat, { ready: false, canSetUp: true });
    const user = userEvent.setup();
    render(<App />);
    await user.click(await tab(/^Chat/));
    await user.click(await screen.findByRole("button", { name: "Start fresh" }));
    expect(screen.getByText(/You'll start with no contacts/)).toBeVisible();
    expect(fake.calls).not.toContain("chatStartFresh");
    // The relays named above are the new chat's.
    await user.type(screen.getByLabelText("Relay 1"), "relay.example.org:9333");
    await user.click(screen.getByRole("button", { name: "Yes, start fresh" }));
    expect(await screen.findByText(/No one yet/)).toBeVisible();
    expect(fake.state.chat.relays).toEqual(["relay.example.org:9333"]);
    // A fresh chat asks for a name.
    await user.type(screen.getByLabelText(/^Your name in chat/), "Alex");
    await user.click(screen.getByRole("button", { name: "Save name" }));
    await waitFor(() => expect(fake.state.chat.name).toBe("Alex"));
  });

  it("keeps this chat over one started on another device, after confirming", async () => {
    openWallet();
    fake.state.chat.otherChat = true;
    const user = userEvent.setup();
    render(<App />);
    await user.click(await tab(/^Chat/));
    await user.click(await screen.findByRole("button", { name: "Keep using this chat" }));
    expect(screen.getByText(/The chat on the other device stops being backed up/)).toBeVisible();
    expect(fake.calls).not.toContain("chatKeepThisChat");
    await user.click(screen.getByRole("button", { name: "Yes, keep this chat" }));
    await waitFor(() => expect(fake.calls).toContain("chatKeepThisChat"));
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "Keep using this chat" })).toBeNull(),
    );
  });

  it("asks for relays when chat has none", async () => {
    openWallet();
    fake.state.chat.relays = [];
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    expect(screen.getByRole("heading", { name: "Choose your chat relays" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Save relays" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("host:port");
    await user.type(screen.getByLabelText("Relay 1"), "relay.example.org:9333");
    await user.click(screen.getByRole("button", { name: "Save relays" }));
    await waitFor(() =>
      expect(screen.queryByRole("heading", { name: "Choose your chat relays" })).toBeNull(),
    );
  });

  it("opens from a chat notification, and its notifications can be switched off", async () => {
    openWallet();
    fake.state.advanced = true;
    fake.state.notices = [
      { id: 1, time: 1791849700, kind: "chat", title: "New message", body: "From Sam", read: false },
    ];
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Notifications (1)" }));
    await user.click(await screen.findByRole("button", { name: "Open chat" }));
    expect(await screen.findByRole("heading", { name: "Chat" })).toBeVisible();

    await user.click(screen.getByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Notifications" }));
    const box = await screen.findByRole("checkbox", { name: /New chat messages/ });
    expect(box).toBeChecked();
    await user.click(box);
    await waitFor(() => expect(fake.state.notifyChat).toBe(false));
    // Chat's own settings: the name and relays.
    await user.click(await screen.findByRole("tab", { name: "Chat" }));
    const chatSettings = await screen.findByRole("region", { name: "Chat" });
    expect(await within(chatSettings).findByLabelText(/^Your name in chat/)).toHaveValue("Alex");
    expect(within(chatSettings).getByLabelText("Relay 1")).toHaveValue("relay.example.org:9333");
    await user.type(within(chatSettings).getByLabelText(/Relay 2/), "second.example.org:9333");
    await user.click(within(chatSettings).getByRole("button", { name: "Save relays" }));
    expect(await within(chatSettings).findByText(/Relays saved/)).toBeVisible();
    expect(fake.state.chat.relays).toEqual(["relay.example.org:9333", "second.example.org:9333"]);
  });
});

describe("Simple and Advanced (ux-guide §3, §6)", () => {
  it("shows Spend only in Advanced mode, after Send and receive, as coming soon", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    const nav = within(await screen.findByRole("navigation", { name: "Sections" }));
    expect(nav.queryByRole("button", { name: /^Spend/ })).toBeNull();
    // Trade stays in Simple mode, marked coming soon.
    expect(nav.getByRole("button", { name: "Trade (coming soon)" })).toBeVisible();
    await user.click(screen.getByRole("checkbox", { name: "Advanced" }));
    const spend = await nav.findByRole("button", { name: "Spend (coming soon)" });
    const names = nav.getAllByRole("button").map((b) => b.getAttribute("aria-label") ?? b.textContent);
    expect(names.indexOf("Spend (coming soon)")).toBe(names.indexOf("Send and receive") + 1);
    await user.click(spend);
    expect(await screen.findByRole("heading", { name: "Spend" })).toBeVisible();
    expect(screen.getByText(/Keystead never holds your money/)).toBeVisible();
    expect(screen.getByText(/Buying opens once Keystead has chosen a gift-card partner/)).toBeVisible();
    // A preview: stores can be looked at, but nothing on it can buy.
    const page = screen.getByRole("heading", { name: "Spend" }).closest("section") as HTMLElement;
    expect(within(page).getByText("Coming soon")).toBeVisible();
    await user.click(within(page).getAllByRole("button")[0]);
    const buying = within(page)
      .getAllByRole("button")
      .filter((b) => /\b(buy|pay)\b/i.test(b.textContent ?? ""));
    expect(buying.length).toBeGreaterThan(0);
    for (const b of buying) expect(b).toBeDisabled();
    // Back to Simple mode: Spend goes, and so does the screen.
    await user.click(screen.getByRole("checkbox", { name: "Advanced" }));
    expect(await screen.findByRole("heading", { name: "Your money" })).toBeVisible();
    expect(nav.queryByRole("button", { name: /^Spend/ })).toBeNull();
  });

  it("keeps Simple mode's connection to one line in Settings, the choices in Advanced", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Connection" }));
    const card = within(screen.getByRole("heading", { name: "Connection" }).parentElement as HTMLElement);
    expect(await card.findByText("Connected to 0 nodes · up to date")).toBeVisible();
    expect(card.queryByLabelText(/^Nodes to connect to/)).toBeNull();
    expect(card.queryByLabelText(/^Light mode/)).toBeNull();
    await user.click(screen.getByRole("checkbox", { name: "Advanced" }));
    const advanced = within(screen.getByRole("heading", { name: "Connection" }).parentElement as HTMLElement);
    expect(await advanced.findByLabelText(/^Nodes to connect to/)).toBeVisible();
  });

  it("says plainly in Settings when it is offline", async () => {
    openWallet();
    fake.state.connection = "offline";
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Connection" }));
    const card = within(screen.getByRole("heading", { name: "Connection" }).parentElement as HTMLElement);
    expect(await card.findByText("Not connected right now · the wallet keeps trying")).toBeVisible();
  });

  it("offers Try again on the offline banner, which asks the app to dial now", async () => {
    openWallet();
    fake.state.connection = "offline";
    const user = userEvent.setup();
    render(<App />);
    const banner = (await screen.findByText(/You are offline/)).closest(".banner") as HTMLElement;
    // Only on the offline banner.
    expect(screen.getAllByRole("button", { name: "Try again" })).toHaveLength(1);
    await user.click(within(banner).getByRole("button", { name: "Try again" }));
    expect(fake.calls).toContain("tryAgain");
    // Said while it tries, and offered again after.
    expect(within(banner).getByRole("button", { name: "Trying…" })).toBeDisabled();
    expect(await within(banner).findByRole("button", { name: "Try again" }, { timeout: 4000 })).toBeEnabled();
  });
});

describe("names and labels (ADR 0095)", () => {
  it("saves someone to the address book from Send, then picks them by name", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Send and receive");
    expect(screen.queryByRole("group", { name: "Who are you paying?" })).toBeNull();
    await user.type(await screen.findByLabelText(/^Their Keystead address/), ADDRESS);
    await screen.findByText("This is a valid Keystead address.");
    // Named and saved in one row, beside the address.
    expect(screen.getByRole("button", { name: "Save to address book" })).toBeDisabled();
    await user.type(screen.getByLabelText("Their name"), "Sam");
    await user.click(screen.getByRole("button", { name: "Save to address book" }));
    await waitFor(() => expect(fake.state.contacts).toEqual([{ address: ADDRESS, name: "Sam" }]));

    // Saved: Sam is chosen, the address box gives way to who it is.
    const people = within(await screen.findByRole("group", { name: "Who are you paying?" }));
    expect(people.getByRole("button", { name: "Sam" })).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByText(/saved address, checked before every send/)).toHaveTextContent("Sending to Sam");
    expect(screen.queryByLabelText(/^Their Keystead address/)).toBeNull();
    expect(screen.queryByRole("button", { name: "Save to address book" })).toBeNull();

    // Someone new: an empty address box again; then Sam, picked by name.
    await user.click(people.getByRole("button", { name: "+ Someone new" }));
    expect(screen.getByLabelText(/^Their Keystead address/)).toHaveValue("");
    expect(people.getByRole("button", { name: "Sam" })).toHaveAttribute("aria-pressed", "false");
    await user.click(people.getByRole("button", { name: "Sam" }));
    expect(people.getByRole("button", { name: "Sam" })).toHaveAttribute("aria-pressed", "true");
    await user.type(screen.getByLabelText(/^Amount/), "1.5");
    await user.click(screen.getByRole("button", { name: "Review send" }));
    const to = (await screen.findByText("To")).parentElement as HTMLElement;
    expect(to).toHaveTextContent("Sam");
    expect(to).toHaveTextContent(ADDRESS);
    await user.click(screen.getByRole("button", { name: "Go back and change" }));

    // Removed from the address book: no more list.
    await user.click(await screen.findByRole("button", { name: "Edit address book" }));
    await user.click(screen.getByRole("button", { name: "Remove Sam" }));
    await waitFor(() => expect(fake.state.contacts).toEqual([]));
    await waitFor(() => expect(screen.queryByRole("group", { name: "Who are you paying?" })).toBeNull());
  });

  it("refuses a name that is too long, saying so", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Send and receive");
    await user.type(await screen.findByLabelText(/^Their Keystead address/), ADDRESS);
    await user.type(await screen.findByLabelText("Their name"), "x".repeat(41));
    await user.click(screen.getByRole("button", { name: "Save to address book" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("1 to 40 characters");
    expect(fake.state.contacts).toEqual([]);
  });

  it("makes a new labelled address in Manage my addresses and shows it", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openReceive(user);
    expect(await screen.findByLabelText("Your address")).toHaveTextContent(ADDRESS);
    await user.click(screen.getByRole("button", { name: "Manage my addresses" }));
    const mine = within(await screen.findByRole("region", { name: "My addresses" }));
    expect(await mine.findByText("Shown now")).toBeVisible();
    await user.type(mine.getByLabelText("Label for a new address"), "Rent");
    await user.click(mine.getByRole("button", { name: "New address" }));
    // Shown at the top, in place of Receive's own, and listed with its label.
    expect(await screen.findByLabelText("Your address")).toHaveTextContent("rkstd1newaddress1");
    expect(screen.getByText(/Showing an address from "Manage my addresses"/)).toBeVisible();
    expect(await mine.findByText("Rent")).toBeVisible();
    expect(fake.state.ownAddrs[0]).toMatchObject({ address: "rkstd1newaddress1", label: "Rent" });

    // Relabelled in place.
    await user.click(mine.getAllByRole("button", { name: "Change label" })[0]);
    const field = mine.getByLabelText(/^Label for rkstd/);
    await user.clear(field);
    await user.type(field, "Rent, flat 2");
    await user.click(mine.getByRole("button", { name: "Save label" }));
    await waitFor(() => expect(fake.state.ownAddrs[0].label).toBe("Rent, flat 2"));

    // Back to the newest.
    await user.click(screen.getByRole("button", { name: "Show the newest address" }));
    expect(await screen.findByLabelText("Your address")).toHaveTextContent(ADDRESS);
  });

  it("names a stake when it is made, and renames it later", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Earn");
    await user.type(await screen.findByLabelText(/How much to stake/), "5");
    await user.type(screen.getByLabelText(/^Name your stake/), "Holiday");
    await user.click(screen.getByRole("button", { name: "Review" }));
    await user.click(await screen.findByRole("button", { name: "Stake now" }));
    await user.click(await screen.findByRole("button", { name: "Done" }));
    // The name goes with the staking transaction.
    expect(fake.state.stakeNames).toEqual({ ["cc".repeat(32)]: "Holiday" });
    const list = within(await screen.findByLabelText("Your staked coins"));
    expect((await list.findAllByText("Holiday"))[0]).toBeVisible();

    await user.click(list.getByRole("button", { name: "Rename" }));
    const name = list.getByLabelText("Stake name");
    await user.clear(name);
    await user.type(name, "Holiday 2027");
    await user.click(list.getByRole("button", { name: "Save name" }));
    await waitFor(() => expect(fake.state.stakeNames.ab).toBe("Holiday 2027"));
  });
});

describe("chat relays (ADR 0094)", () => {
  const PROJECT = ["162.35.175.139:29333", "162.35.171.77:29333"];
  const tab = async (name: string | RegExp) =>
    within(await screen.findByRole("navigation", { name: "Sections" })).getByRole("button", { name });
  const openChat = async (user: ReturnType<typeof userEvent.setup>) => {
    await user.click(await tab(/^Chat/));
    return screen.findByRole("heading", { name: "Chat" });
  };

  it("shows Simple mode one line, and the relays themselves in Advanced, labelled", async () => {
    openWallet();
    Object.assign(fake.state.chat, { relays: [...PROJECT], projectRelays: [...PROJECT] });
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    expect(
      await screen.findByText(/Messages go through 2 relays, run by the Keystead project\./),
    ).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Chat" }));
    const chatSettings = await screen.findByRole("region", { name: "Chat" });
    expect(
      await within(chatSettings).findByText("Messages go through 2 relays, run by the Keystead project."),
    ).toBeVisible();
    expect(within(chatSettings).queryByLabelText("Relay 1")).toBeNull();
    expect(within(chatSettings).getByText(/turn on Advanced mode/)).toBeVisible();
    await user.click(screen.getByRole("checkbox", { name: "Advanced" }));
    expect(await within(chatSettings).findByLabelText(/^Relay 1/)).toHaveValue(PROJECT[0]);
    expect(within(chatSettings).getAllByText("Run by the Keystead project")).toHaveLength(2);
  });

  it("names someone else's relay without the project's label", async () => {
    openWallet();
    Object.assign(fake.state.chat, {
      relays: ["relay.example.org:9333", PROJECT[0]],
      projectRelays: [...PROJECT],
    });
    const user = userEvent.setup();
    render(<App />);
    await openChat(user);
    expect(await screen.findByText(/Messages go through 2 relays\./)).toBeVisible();
    expect(screen.queryByText(/run by the Keystead project/)).toBeNull();
  });

  it("starts set-up with the project's relays filled in", async () => {
    openWallet();
    Object.assign(fake.state.chat, { ready: false, canSetUp: true, projectRelays: [...PROJECT] });
    const user = userEvent.setup();
    render(<App />);
    await user.click(await tab(/^Chat/));
    expect(await screen.findByLabelText(/^Relay 1/)).toHaveValue(PROJECT[0]);
    expect(screen.getByLabelText(/^Relay 2/)).toHaveValue(PROJECT[1]);
  });
});

describe("Bitcoin (ADR 0090)", () => {
  it("values bitcoin in dollars to the cent", () => {
    expect(btcDollars("0.05", "60000.00")).toBe("about $3,000.00");
    expect(btcDollars("0.00000001", "60000.00")).toBe("about $0.00");
    expect(btcDollars("1.5", "67123.45")).toBe("about $100,685.17");
    expect(btcDollars("0.05", null)).toBe("price not available yet");
    expect(btcDollars("not a number", "60000.00")).toBe("price not available yet");
  });

  it("shows no dollar value for a test network's coins, even with a price (owner, 2026-12-20)", () => {
    for (const network of ["testnet", "regtest"]) {
      setShownNetwork(network);
      expect(btcDollars("2120", "43.56")).toBe("test coins, no value");
      expect(btcDollars("1", "1.00")).toBe("test coins, no value");
    }
    // Before the status says which network: no dollars either.
    setShownNetwork(null);
    expect(btcDollars("0.05", "60000.00")).toBe("price not available yet");
    setShownNetwork("mainnet");
    expect(btcDollars("0.05", "60000.00")).toBe("about $3,000.00");
  });

  it("on a test network, Home's coin lines and each coin's page carry no dollars", async () => {
    openWallet();
    // The fake still sends prices: the interface itself must leave them out.
    fake.state.statusNetwork = "testnet";
    Object.assign(fake.state, { btcOn: true, ltcOn: true });
    const user = userEvent.setup();
    render(<App />);
    const ltc = within(await screen.findByRole("region", { name: "Litecoin" }));
    expect(ltc.getByText("2 LTC")).toBeVisible();
    expect(ltc.getByText("test coins, no value")).toBeVisible();
    const btc = within(screen.getByRole("region", { name: "Bitcoin" }));
    expect(btc.getByText("test coins, no value")).toBeVisible();
    expect(document.body.textContent).not.toMatch(/about \$/);

    await user.click(btc.getByRole("button", { name: "Open Bitcoin" }));
    expect(await screen.findByRole("heading", { name: "Bitcoin", level: 1 })).toBeVisible();
    // No coin's value and no price per coin. The daily limit, set in
    // dollars, still says what is left of it: spending safety runs as on
    // mainnet (a limit, not a value of these coins).
    const page = document.body.textContent ?? "";
    expect(page).toContain("test coins, no value");
    expect(page).not.toMatch(/\$[\d,]+\.\d\d per/);
    expect(page.replace(/You can still send about \$[\d,.]+ today/, "")).not.toMatch(/about \$/);
  });

  it("is off until turned on in Advanced settings; then it is a coin in Send and receive and a line on Home", async () => {
    // Dollar values are shown on mainnet only.
    fake.state.statusNetwork = "mainnet";
    openWallet();
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByRole("button", { name: "Home" })).toBeVisible();
    expect(screen.queryByRole("button", { name: "Bitcoin" })).toBeNull();

    await user.click(screen.getByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Coins" }));
    const settings = within(await screen.findByRole("region", { name: "Bitcoin" }));
    await user.click(settings.getByLabelText("Use Bitcoin in this wallet"));
    expect(await settings.findByText("Saved.")).toBeVisible();
    expect(fake.state.btcOn).toBe(true);

    // Turning it off asks for the password first (ADR 0093); keeping
    // it on asks nothing.
    await user.click(settings.getByLabelText("Use Bitcoin in this wallet"));
    expect(fake.state.btcOn).toBe(true);
    await user.click(settings.getByRole("button", { name: "Turn Bitcoin off" }));
    expect(await settings.findByRole("alert")).toHaveTextContent("needs your password");
    expect(fake.state.btcOn).toBe(true);
    await user.click(settings.getByRole("button", { name: "Keep Bitcoin on" }));
    expect(settings.queryByRole("button", { name: "Turn Bitcoin off" })).toBeNull();

    await user.click(screen.getByRole("button", { name: "Back to wallet" }));
    const line = within(await screen.findByRole("region", { name: "Bitcoin" }));
    expect(line.getByText("0.05 BTC")).toBeVisible();
    expect(line.getByText("about $3,000.00")).toBeVisible();
    await user.click(line.getByRole("button", { name: "Open Bitcoin" }));
    expect(await screen.findByRole("heading", { name: "Bitcoin", level: 1 })).toBeVisible();
    expect(screen.getByText(/0.01 BTC: arriving, not in a block yet/)).toBeVisible();
    // A payment in a block, not yet deep enough to pass on.
    expect(
      screen.getByText(
        "0.02 BTC: received; it can be sent on after 2 more blocks (about 20 minutes), once it is very unlikely to be reversed",
      ),
    ).toBeVisible();
    expect(screen.getByText(/You can still send about \$950.00 today/)).toBeVisible();
    // Its own page has no sidebar item; receiving is Send and receive's, BTC chosen.
    expect(
      within(screen.getByRole("navigation", { name: "Sections" })).queryByRole("button", { name: "Bitcoin" }),
    ).toBeNull();
    await user.click(screen.getByRole("button", { name: "Receive bitcoin" }));
    expect(await screen.findByRole("tab", { name: "Receive" })).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("button", { name: "BTC" })).toHaveAttribute("aria-pressed", "true");
    expect(await screen.findByLabelText("Your bitcoin address")).toHaveTextContent("bcrt1qreceivehere");
    // KSTD again: the wallet's own address.
    await user.click(screen.getByRole("button", { name: "KSTD" }));
    expect(await screen.findByLabelText("Your address")).toHaveTextContent(ADDRESS);
  });

  it("shows a new wallet getting Bitcoin ready, then its address", async () => {
    openWallet();
    fake.state.btcOn = true;
    fake.state.btcReady = { checked: 120000, of_about: 240000, secs_left: 150 };
    const user = userEvent.setup();
    render(<App />);
    const line = within(await screen.findByRole("region", { name: "Bitcoin" }));
    await user.click(line.getByRole("button", { name: "Open Bitcoin" }));
    await user.click(await screen.findByRole("button", { name: "Receive bitcoin" }));
    const ready = await screen.findByText("Getting bitcoin ready for your new wallet");
    expect(ready).toBeVisible();
    expect(screen.getByText(/Checked 120,000 of about 240,000 blocks · About 3 minutes left/)).toBeVisible();
    expect(screen.getByRole("progressbar", { name: "Getting bitcoin ready for your new wallet" })).toHaveAttribute(
      "value",
      "120000",
    );
    // A normal wait: no error, and no address yet.
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByLabelText("Your bitcoin address")).toBeNull();
    // The first sync ends: the address replaces the note.
    fake.state.btcReady = null;
    expect(
      await screen.findByLabelText("Your bitcoin address", undefined, { timeout: 4000 }),
    ).toHaveTextContent("bcrt1qreceivehere");
    expect(screen.queryByText("Getting bitcoin ready for your new wallet")).toBeNull();
  });

  it("warns of a look-alike address and a guessed fee before a BTC send", async () => {
    openWallet();
    fake.state.btcOn = true;
    fake.state.btcLookalike = "bcrt1qsomeonelse0000000000000000000000000else";
    fake.state.btcFeeNote = "The network fee is a guess: no recent Bitcoin blocks could be read.";
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Send and receive");
    await user.click(await screen.findByRole("button", { name: "BTC" }));
    await user.type(await screen.findByLabelText("Their Bitcoin address"), "bcrt1qsomeoneelse");
    await user.type(screen.getByLabelText(/^Amount/), "0.001");
    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    const alerts = screen.getAllByRole("alert").map((a) => a.textContent ?? "");
    expect(alerts.some((a) => a.includes("starts and ends like one you have used before"))).toBe(true);
    expect(alerts.some((a) => a.includes("bcrt1qsomeonelse0000000000000000000000000else"))).toBe(true);
    // The look-alike warning stands in for the plainer "not sent here before".
    expect(screen.queryByText(/You have not sent to this address before/)).toBeNull();
    expect(screen.getByText(/The network fee is a guess/)).toBeVisible();
  });

  it("sends after a review, then can speed the payment up", async () => {
    // Dollar values are shown on mainnet only.
    fake.state.statusNetwork = "mainnet";
    openWallet();
    fake.state.btcOn = true;
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Send and receive");
    await user.click(await screen.findByRole("button", { name: "BTC" }));
    await user.type(await screen.findByLabelText("Their Bitcoin address"), "bcrt1qsomeoneelse");
    await user.type(screen.getByLabelText(/^Amount/), "0.001");
    await user.click(screen.getByRole("button", { name: "Review send" }));

    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    expect(screen.getByText("about $60.00")).toBeVisible();
    expect(screen.getByText(/You have not sent to this address before/)).toBeVisible();
    expect(screen.queryByText(/Prices are out of date/)).toBeNull();
    await user.click(screen.getByRole("button", { name: "Send now" }));
    expect(await screen.findByText(/Sent. It is on its way/)).toBeVisible();
    expect(fake.calls).toContain("confirmBtcSend");

    // Speeding up is in Bitcoin's history, on its page from Home.
    await openSection(user, "Home");
    const line = within(await screen.findByRole("region", { name: "Bitcoin" }));
    await user.click(line.getByRole("button", { name: "Open Bitcoin" }));
    await user.click(await screen.findByRole("button", { name: "Speed up" }));
    await waitFor(() => expect(fake.state.btcSpedUp).toBe("ff".repeat(32)));
  });

  it("says when prices are out of date, and makes a large payment wait 24 hours", async () => {
    // Dollar values are shown on mainnet only.
    fake.state.statusNetwork = "mainnet";
    openWallet();
    fake.state.btcOn = true;
    fake.state.btcPriceFresh = false;
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Send and receive");
    await user.click(await screen.findByRole("button", { name: "BTC" }));
    expect(await screen.findByText(/about \$3,000.00 \(price out of date\)/)).toBeVisible();
    await user.type(await screen.findByLabelText("Their Bitcoin address"), "bcrt1qsomeoneelse");
    await user.type(screen.getByLabelText(/^Amount/), "0.01");
    await user.click(screen.getByRole("button", { name: "Review send" }));

    expect(await screen.findByRole("heading", { name: "This payment waits 24 hours" })).toBeVisible();
    expect(
      screen.getByText("Prices are out of date, so your daily limit counts at a safer rate until they update."),
    ).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Wait 24 hours, then send" }));
    expect(await screen.findByText(/Scheduled. 0.01 BTC can be sent from/)).toBeVisible();
    const waiting = within(await screen.findByRole("region", { name: "Bitcoin payments waiting" }));
    await user.click(waiting.getByRole("button", { name: "Cancel this payment" }));
    await waitFor(() => expect(fake.state.btcWaiting).toEqual([]));
  });
});

describe("Litecoin (phase 8 L4)", () => {
  it("is off until turned on; then it is a coin beside KSTD and Bitcoin, sending after a review", async () => {
    // Dollar values are shown on mainnet only.
    fake.state.statusNetwork = "mainnet";
    openWallet();
    fake.state.advanced = true;
    fake.state.btcOn = true;
    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByRole("button", { name: "Home" })).toBeVisible();
    expect(screen.queryByRole("region", { name: "Litecoin" })).toBeNull();

    await user.click(screen.getByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Coins" }));
    const settings = within(await screen.findByRole("region", { name: "Litecoin" }));
    await user.click(settings.getByLabelText("Use Litecoin in this wallet"));
    expect(await settings.findByText("Saved.")).toBeVisible();
    expect(fake.state.ltcOn).toBe(true);

    // Turning it off asks for the password first, as for Bitcoin.
    await user.click(settings.getByLabelText("Use Litecoin in this wallet"));
    expect(fake.state.ltcOn).toBe(true);
    await user.click(settings.getByRole("button", { name: "Turn Litecoin off" }));
    expect(await settings.findByRole("alert")).toHaveTextContent("needs your password");
    expect(fake.state.ltcOn).toBe(true);
    await user.type(settings.getByLabelText("Password"), "right password");
    await user.click(settings.getByRole("button", { name: "Turn Litecoin off" }));
    expect(await settings.findByText("Saved.")).toBeVisible();
    expect(fake.state.ltcOn).toBe(false);
    await user.click(settings.getByLabelText("Use Litecoin in this wallet"));
    expect(await settings.findByText("Saved.")).toBeVisible();
    expect(fake.state.ltcOn).toBe(true);

    await user.click(screen.getByRole("button", { name: "Back to wallet" }));
    const line = within(await screen.findByRole("region", { name: "Litecoin" }));
    expect(line.getByText("2 LTC")).toBeVisible();
    expect(line.getByText("about $116.00")).toBeVisible();

    // Receive: its own address, in its own words.
    await openSection(user, "Send and receive");
    const coins = within(await screen.findByRole("group", { name: "Which coin?" }));
    expect(coins.getAllByRole("button").map((b) => b.textContent)).toEqual(["KSTD", "BTC", "LTC"]);
    await user.click(screen.getByRole("tab", { name: "Receive" }));
    await user.click(coins.getByRole("button", { name: "LTC" }));
    expect(await screen.findByLabelText("Your litecoin address")).toHaveTextContent("tltc1qreceivehere");
    expect(screen.getByText(/Only send litecoin here/)).toBeVisible();

    // Send, after the review.
    await user.click(screen.getByRole("tab", { name: "Send" }));
    await user.type(await screen.findByLabelText("Their Litecoin address"), "tltc1qsomeoneelse");
    await user.type(screen.getByLabelText(/^Amount/), "0.5");
    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    expect(screen.getByText("about $29.00")).toBeVisible();
    expect(screen.getByText(/Litecoin payments usually confirm within a few minutes/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Send now" }));
    expect(await screen.findByText(/on its way to the Litecoin network/)).toBeVisible();
    expect(fake.calls).toContain("confirmLtcSend");
    expect(fake.calls).not.toContain("confirmBtcSend");

    // Its page: history, with a speed-up for the unconfirmed payment
    // (ADR 0117 #2; tested in "speeds up a Litecoin payment").
    await openSection(user, "Home");
    await user.click(
      within(await screen.findByRole("region", { name: "Litecoin" })).getByRole("button", {
        name: "Open Litecoin",
      }),
    );
    expect(await screen.findByRole("heading", { name: "Litecoin", level: 1 })).toBeVisible();
    expect(await screen.findByText("Sent 0.5 LTC")).toBeVisible();
    expect(screen.getByRole("button", { name: "Speed up" })).toBeVisible();
  });

  it("says how far a restore checking Litecoin's history has got (review of 6.4, M-4)", async () => {
    openWallet();
    Object.assign(fake.state, { ltcOn: true, ltcRestoring: { block: 1500000, of: 3201407 } });
    const user = userEvent.setup();
    render(<App />);
    const progress = /Restoring Litecoin history: block 1,500,000 of 3,201,407\. This can take an hour/;
    const line = within(await screen.findByRole("region", { name: "Litecoin" }));
    expect(await line.findByText(progress)).toBeVisible();
    await user.click(line.getByRole("button", { name: "Open Litecoin" }));
    expect(await screen.findByRole("heading", { name: "Litecoin", level: 1 })).toBeVisible();
    // The page's sync line, in the catalog's words (not the app's English).
    const statuses = screen.getAllByRole("status").filter((s) => progress.test(s.textContent ?? ""));
    expect(statuses.length).toBeGreaterThan(0);
  });
});

describe("SOL (phase 8 S2)", () => {
  it("is off until turned on; then shows the agreed balance, the rent kept back, and receives", async () => {
    // Dollar values are shown on mainnet only.
    fake.state.statusNetwork = "mainnet";
    openWallet();
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByRole("button", { name: "Home" })).toBeVisible();
    expect(screen.queryByRole("region", { name: "Solana" })).toBeNull();

    await user.click(screen.getByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Coins" }));
    const settings = within(await screen.findByRole("region", { name: "Solana" }));
    expect(settings.getByText(/shown only when two/)).toBeVisible();
    await user.click(settings.getByLabelText("Use SOL in this wallet"));
    expect(await settings.findByText("Saved.")).toBeVisible();

    await user.click(screen.getByRole("button", { name: "Back to wallet" }));
    const line = within(await screen.findByRole("region", { name: "Solana" }));
    // Two decimals on Home, cut not rounded; exact in the tooltip.
    expect(line.getByText("1.49 SOL")).toHaveAttribute("title", "1.49934976 SOL");
    expect(line.getByText("about $149.93")).toBeVisible();
    await user.click(line.getByRole("button", { name: "Open Solana" }));
    expect(await screen.findByRole("heading", { name: "Solana", level: 1 })).toBeVisible();
    expect(screen.getByText("Not spendable yet: 0.00065024 SOL")).toBeVisible();
    expect(screen.getByText(/its rent minimum/)).toBeVisible();
    expect(screen.getByText("Checked by 2 Solana servers run by different companies.")).toBeVisible();

    // Receive: its own address. Send says plainly it isn't built yet.
    await user.click(screen.getByRole("button", { name: "Receive SOL" }));
    expect(await screen.findByLabelText("Your SOL address")).toHaveTextContent(
      "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk",
    );
    // Send, after the review and the app's own approval.
    await user.click(screen.getByRole("tab", { name: "Send" }));
    await user.type(await screen.findByLabelText("Their Solana address"), "5ZWj7a1f8tWkjBESHKgrLmXshuXxqeY9SYcfbshpAqPG");
    await user.type(screen.getByLabelText(/^Amount/), "0.5");
    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    expect(screen.getByText("about $50.00")).toBeVisible();
    expect(screen.getByText(/You have not sent to this address before/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Send now" }));
    expect(await screen.findByText(/on its way to the Solana network/)).toBeVisible();
    expect(fake.calls).toContain("confirmSolSend");
  });

  it("says plainly when the servers disagree", async () => {
    openWallet();
    fake.state.solOn = true;
    fake.state.solSync = "disagree";
    const user = userEvent.setup();
    render(<App />);
    const line = within(await screen.findByRole("region", { name: "Solana" }));
    await user.click(line.getByRole("button", { name: "Open Solana" }));
    expect(await screen.findByText(/another said something else/)).toHaveClass("note-warn");
  });
});

describe("ETH and USDC (ADR 0098)", () => {
  it("is off until turned on; then shows both balances, receives, sends USDC and speeds it up", async () => {
    // Dollar values are shown on mainnet only.
    fake.state.statusNetwork = "mainnet";
    openWallet();
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByRole("button", { name: "Home" })).toBeVisible();
    expect(screen.queryByRole("region", { name: "Ethereum" })).toBeNull();

    await user.click(screen.getByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Coins" }));
    const settings = within(await screen.findByRole("region", { name: "Ethereum and USD Coin" }));
    expect(settings.getByText(/shown only when two of them agree/)).toBeVisible();
    expect(settings.getByText(/can freeze the USDC/)).toBeVisible();
    await user.click(settings.getByLabelText("Use ETH and USDC in this wallet"));
    expect(await settings.findByText("Saved.")).toBeVisible();

    // Two lines on Home: ETH, with what isn't spendable yet, and USDC.
    await user.click(screen.getByRole("button", { name: "Back to wallet" }));
    const eth = within(await screen.findByRole("region", { name: "Ethereum" }));
    expect(eth.getByText("0.5 ETH")).toHaveAttribute("title", "0.5 ETH");
    expect(eth.getByText("about $1,000.00")).toBeVisible();
    expect(eth.getByText("+0.1 ETH not spendable yet")).toBeVisible();
    const usdc = within(screen.getByRole("region", { name: "USD Coin" }));
    expect(usdc.getByText("6 USDC")).toBeVisible();

    await user.click(eth.getByRole("button", { name: "Open Ethereum" }));
    expect(await screen.findByRole("heading", { name: "Ethereum", level: 1 })).toBeVisible();
    expect(screen.getByText("Not spendable yet: 0.1 ETH")).toBeVisible();
    expect(screen.getByText("Checked by 2 Ethereum servers run by different companies.")).toBeVisible();

    // Receive: one address for both.
    await user.click(screen.getByRole("button", { name: "Receive" }));
    expect(await screen.findByLabelText("Your Ethereum address")).toHaveTextContent(
      "0x9858EfFD232B4033E47d90003D41EC34EcaEda94",
    );

    // Send USDC: the fee in ETH, said plainly; then the app's own approval.
    await user.click(screen.getByRole("tab", { name: "Send" }));
    await user.click(screen.getByRole("button", { name: "USDC" }));
    await user.type(await screen.findByLabelText("Their Ethereum address"), "0x6Fac4D18c912343BF86fa7049364Dd4E424Ab9C0");
    await user.type(screen.getByLabelText(/^Amount/), "2.5");
    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    expect(screen.getByText(/the fee is paid in a little ETH/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Send now" }));
    expect(await screen.findByText(/on its way to the Ethereum network/)).toBeVisible();
    expect(fake.calls).toContain("confirmEthSend");

    // On its way: sped up, with the higher fee confirmed on purpose.
    await user.click(screen.getByRole("button", { name: "Home" }));
    await user.click(within(await screen.findByRole("region", { name: "Ethereum" })).getByRole("button", { name: "Open Ethereum" }));
    const way = within(await screen.findByRole("region", { name: "On their way" }));
    await user.click(way.getByRole("button", { name: "Speed up" }));
    expect(await way.findByText(/confirm it to go ahead/)).toBeVisible();
    await user.click(way.getByRole("button", { name: "Use the higher fee anyway" }));
    expect(await screen.findByRole("heading", { name: "Speed up this payment?" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Speed it up" }));
    expect(fake.calls).toContain("confirmEthReplace");
  });

  it("the Ethereum page lists ETH and USDC together, with what couldn't be checked", async () => {
    openWallet();
    const row = (more: Partial<EthHistory["items"][number]>): EthHistory["items"][number] => ({
      id: `0x${"ab".repeat(32)}`,
      asset: "ETH",
      direction: "sent",
      amount: "0.01",
      counterparty: "0x6Fac4D18c912343BF86fa7049364Dd4E424Ab9C0",
      fee: null,
      fee_is_max: false,
      status: "final",
      status_words: "Final",
      block: 7000000,
      time: null,
      time_estimated: false,
      derived: false,
      ...more,
    });
    Object.assign(fake.state, {
      ethOn: true,
      ethHistory: {
        items: [
          row({
            status: "waiting",
            status_words: "Waiting to go into a block",
            fee: "0.0001",
            fee_is_max: true,
            block: null,
            time: 1791849700,
          }),
          row({ id: `0x${"cd".repeat(32)}`, asset: "USDC", direction: "received", amount: "7" }),
          row({
            id: "balance-7000001",
            direction: "received",
            amount: "0.5",
            counterparty: null,
            derived: true,
            time: 1791849800,
          }),
        ],
        sync: "disagree",
        sync_words:
          "Some USDC payments couldn't be checked because Ethereum servers disagree. What they agree on is shown; the rest is asked again.",
        incomplete: false,
        notes: ["USDC payments before Ethereum block 6949600 (about 2026-10-25) aren't listed."],
      },
    });
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Home");
    await user.click(await screen.findByRole("button", { name: "Open Ethereum" }));
    const page = within(
      (await screen.findByRole("heading", { name: "Ethereum history" })).parentElement as HTMLElement,
    );
    // Each row says which asset, and where the money went or came from.
    expect(await page.findByText("Sent 0.01 ETH")).toBeVisible();
    expect(page.getByText(/Waiting to go into a block/)).toBeVisible();
    expect(page.getByText(/fee up to 0\.0001 ETH/)).toBeVisible();
    expect(page.getByText("Received 7 USDC")).toBeVisible();
    expect(page.getByText("Received 0.5 ETH")).toBeVisible();
    expect(page.getByText(/worked out from your balance; the sender isn't shown/)).toBeVisible();
    expect(page.getByText(/Ethereum block 7000000/)).toBeVisible();
    // What servers disagreed on, and what isn't listed, said plainly.
    expect(page.getByText(/couldn't be checked because Ethereum servers disagree/)).toBeVisible();
    expect(page.getByText(/before Ethereum block 6949600/)).toBeVisible();
    expect(page.queryByText("No ETH or USDC payments yet.")).toBeNull();
    // The old placeholder is gone.
    expect(screen.queryByText(/comes in a later version/)).toBeNull();
  });

  it("the Ethereum page says no payments only when the history was checked", async () => {
    openWallet();
    Object.assign(fake.state, { ethOn: true });
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Home");
    await user.click(await screen.findByRole("button", { name: "Open Ethereum" }));
    const heading = await screen.findByRole("heading", { name: "Ethereum history" });
    const page = within(heading.parentElement as HTMLElement);
    // Still starting: why the list is empty, never a bare empty list.
    expect(await page.findByText("Asking Ethereum servers for your history…")).toBeVisible();
    expect(page.queryByText("No ETH or USDC payments yet.")).toBeNull();
  });

  it("the Ethereum page's empty list says so once checked", async () => {
    openWallet();
    Object.assign(fake.state, {
      ethOn: true,
      ethHistory: { items: [], sync: "ok", sync_words: "", incomplete: false, notes: [] },
    });
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Home");
    await user.click(await screen.findByRole("button", { name: "Open Ethereum" }));
    const page = within(
      (await screen.findByRole("heading", { name: "Ethereum history" })).parentElement as HTMLElement,
    );
    expect(await page.findByText("No ETH or USDC payments yet.")).toBeVisible();
  });
});

describe("XMR (ADR 0059, ADR 0098)", () => {
  it("takes the user's own node in Advanced settings, and goes back to the public nodes", async () => {
    openWallet();
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Coins" }));
    const settings = within(await screen.findByRole("region", { name: "Monero" }));
    expect(settings.getByText(/trusts its answers alone/)).toBeVisible();
    const use = settings.getByRole("button", { name: "Use this node" });
    expect(use).toBeDisabled();
    const field = settings.getByLabelText("Node address");
    await user.type(field, "ftp://node");
    await user.click(use);
    expect(await settings.findByText(/must start with http:\/\/ or https:\/\//)).toBeVisible();
    await user.clear(field);
    await user.type(field, "http://127.0.0.1:18081");
    // XMR review #3: a node is a loosening: the password, then 24 hours.
    await user.click(use);
    expect(await settings.findByText("Using your own Monero node needs your password.")).toBeVisible();
    expect(fake.state.xmrOwnNodeWaiting).toBeNull();
    await user.type(settings.getByLabelText("Password"), "correct horse battery");
    await user.click(use);
    expect(await settings.findByText(/http:\/\/127\.0\.0\.1:18081 will be used from/)).toBeVisible();
    expect(fake.state.xmrOwnNodeWaiting).toBe("http://127.0.0.1:18081");
    expect(fake.state.xmrOwnNode).toBeNull();
    expect(settings.getByLabelText("Password")).toHaveValue("");
    // Not chosen by the user: cancelled at once, no password.
    await user.click(settings.getByRole("button", { name: "Cancel this change" }));
    await waitFor(() => expect(fake.state.xmrOwnNodeWaiting).toBeNull());
    expect(settings.queryByText(/will be used from/)).toBeNull();
  });

  it("goes back to the public nodes at once, with no password", async () => {
    openWallet();
    Object.assign(fake.state, { advanced: true, xmrOwnNode: "http://127.0.0.1:18081" });
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Coins" }));
    const settings = within(await screen.findByRole("region", { name: "Monero" }));
    expect(await settings.findByText("Using your own node: http://127.0.0.1:18081")).toBeVisible();
    await user.click(settings.getByRole("button", { name: "Use the public nodes" }));
    await waitFor(() => expect(fake.state.xmrOwnNode).toBeNull());
    expect(settings.queryByText(/Using your own node/)).toBeNull();
  });


  it("is off until turned on; then shows what can be spent and what can't yet, receives and sends", async () => {
    // Dollar values are shown on mainnet only.
    fake.state.statusNetwork = "mainnet";
    openWallet();
    fake.state.advanced = true;
    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByRole("button", { name: "Home" })).toBeVisible();
    expect(screen.queryByRole("region", { name: "Monero" })).toBeNull();

    await user.click(screen.getByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Coins" }));
    const settings = within(await screen.findByRole("region", { name: "Monero" }));
    expect(settings.getByText(/your private view key never leaves it/)).toBeVisible();
    await user.click(settings.getByLabelText("Use XMR in this wallet"));
    expect(await settings.findByText("Saved.")).toBeVisible();
    // Where scanning starts is always shown, with "Search earlier".
    expect(await settings.findByText(/from Monero block 2,235,000/)).toBeVisible();
    expect(settings.getByRole("button", { name: "Search earlier" })).toBeDisabled();

    // Home: what can be spent, and what can't yet, beside it.
    await user.click(screen.getByRole("button", { name: "Back to wallet" }));
    const line = within(await screen.findByRole("region", { name: "Monero" }));
    expect(line.getByText("1.25 XMR")).toBeVisible();
    expect(line.getByText("about $375.00")).toBeVisible();
    expect(line.getByText("+0.01 XMR not spendable yet")).toBeVisible();

    await user.click(line.getByRole("button", { name: "Open Monero" }));
    expect(await screen.findByRole("heading", { name: "Monero", level: 1 })).toBeVisible();
    expect(screen.getByText("Not spendable yet: 0.01 XMR")).toBeVisible();
    expect(screen.getByText(/10 blocks after it arrives, about 20 minutes/)).toBeVisible();

    // Receive: a fresh subaddress each time; the main address in Advanced mode.
    await user.click(screen.getByRole("button", { name: "Receive XMR" }));
    expect(await screen.findByLabelText("Your XMR address")).toHaveTextContent(/^71{94}$/);
    await user.click(screen.getByRole("button", { name: "New address" }));
    expect(await screen.findByLabelText("Your XMR address")).toHaveTextContent(/^72{94}$/);
    expect(await screen.findByLabelText("Your main XMR address")).toHaveTextContent(/^53ePwJoJ/);

    // Send: the most the fee can be, said plainly; then the app's own approval.
    await user.click(screen.getByRole("tab", { name: "Send" }));
    await user.type(
      await screen.findByLabelText("Their Monero address"),
      "53ePwJoJDV5ZL81653f6b3BWpU5u6XZ2SRdAaM1MxLCGDcTq6mKi9D11ZgN2hbmCdS9j66xu8Wz3J9wgiwkYssLnEExDU4i",
    );
    await user.type(screen.getByLabelText(/^Amount/), "0.5");
    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    expect(screen.getByText(/at most 0.01 XMR \(usually far less\)/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Send now" }));
    expect(await screen.findByText(/counts as sent once it is in a block/)).toBeVisible();
    expect(fake.calls).toContain("confirmXmrSend");
  });

  it("lists payments in and out on the Monero page, and says when there are none", async () => {
    // Dollar values are shown on mainnet only.
    fake.state.statusNetwork = "mainnet";
    const row = (over: Partial<XmrHistoryItem>): XmrHistoryItem => ({
      txid: "aa".repeat(32),
      outgoing: false,
      amount: "1",
      fee: null,
      at_most: false,
      height: 2240000,
      confirmations: 301,
      needed: 10,
      state: "done",
      miner: false,
      unlock_block: null,
      unlock_time: null,
      about_time: null,
      ...over,
    });
    openWallet();
    Object.assign(fake.state, {
      xmrOn: true,
      xmrNeedsStart: false,
      xmrRingRetry: false,
      xmrHistory: [
        row({ txid: "01".repeat(32), outgoing: true, amount: "0.4", at_most: true, height: null, confirmations: 0, state: "pending" }),
        row({ txid: "02".repeat(32), amount: "0.25", height: 2240297, confirmations: 4, state: "confirming" }),
        row({ txid: "03".repeat(32), outgoing: true, amount: "0.5", fee: "0.00003", height: 2240200 }),
        row({ txid: "04".repeat(32), outgoing: true, amount: "0.2", height: 2240100 }),
        row({ txid: "05".repeat(32), amount: "2", height: 2240000 }),
      ],
    });
    const user = userEvent.setup();
    const { unmount } = render(<App />);
    const line = within(await screen.findByRole("region", { name: "Monero" }));
    await user.click(line.getByRole("button", { name: "Open Monero" }));
    const card = within(await screen.findByRole("region", { name: "Monero history" }));
    const items = await card.findAllByRole("listitem");
    expect(items).toHaveLength(5);
    expect(items[0]).toHaveTextContent("Sending at most 0.4 XMR (about $120.00) · Not in a block yet · some comes back as change");
    expect(items[1]).toHaveTextContent(
      "Received 0.25 XMR (about $75.00) · Not spendable yet: confirming, 4 of 10 blocks (about 12 minutes more) · block 2,240,297",
    );
    expect(items[2]).toHaveTextContent("Sent 0.5 XMR (about $150.00) · Confirmed (301 blocks) · network fee 0.00003 XMR · block 2,240,200");
    expect(items[3]).toHaveTextContent("Sent 0.2 XMR (about $60.00) · Confirmed (301 blocks) · network fee included");
    expect(items[4]).toHaveTextContent("Received 2 XMR (about $600.00) · Confirmed (301 blocks) · block 2,240,000");
    expect(card.queryByText(/later version/)).toBeNull();
    expect(fake.calls).toContain("xmrHistory");
    unmount();

    fake.state.xmrHistory = [];
    render(<App />);
    const again = within(await screen.findByRole("region", { name: "Monero" }));
    await user.click(again.getByRole("button", { name: "Open Monero" }));
    const empty = within(await screen.findByRole("region", { name: "Monero history" }));
    expect(empty.getByText("No XMR payments yet.")).toBeVisible();
  });

  it("asks a restored wallet when it was made, and waits for a go-ahead before trying decoys again", async () => {
    openWallet();
    Object.assign(fake.state, { advanced: true, xmrOn: true, xmrNeedsStart: true, xmrRingRetry: true });
    const user = userEvent.setup();
    render(<App />);
    const line = within(await screen.findByRole("region", { name: "Monero" }));
    expect(line.getByText(/Tell the wallet about when you made it/)).toBeVisible();
    await user.click(line.getByRole("button", { name: "Open Monero" }));
    const ask = within(await screen.findByRole("region", { name: "Find your XMR" }));
    await user.click(ask.getByLabelText("No, only in Keystead"));
    const month = ask.getByLabelText("About when did you make this wallet?");
    await user.clear(month);
    await user.type(month, "2026-09");
    await user.click(ask.getByRole("button", { name: "Start looking" }));
    expect(fake.state.xmrStartTime).toBe(Date.UTC(2026, 8, 1) / 1000);

    // A failed decoy choice: tried again only when the user says so.
    expect(await screen.findByText(/A payment couldn't be made last time/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByText("You can try the payment again now.")).toBeVisible();
    expect(fake.calls).toContain("xmrAllowRingRetry");
  });

  it("offers the fee priority in Advanced mode only, and sends the one chosen", async () => {
    openWallet();
    Object.assign(fake.state, { advanced: true, xmrOn: true });
    const user = userEvent.setup();
    const { unmount } = render(<App />);
    await openSection(user, "Send and receive");
    await user.click(await screen.findByRole("button", { name: "XMR" }));
    const choice = within(await screen.findByRole("group", { name: "How fast should it go?" }));
    expect(choice.getByLabelText("Normal")).toBeChecked();
    await user.click(choice.getByLabelText("Faster (higher fee)"));
    await user.type(screen.getByLabelText("Their Monero address"), "5someone");
    await user.type(screen.getByLabelText(/^Amount/), "0.1");
    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    expect(fake.state.xmrPriority).toBe("elevated");
    // XMR review #7: the speed chosen is restated, and a capped rate said.
    expect(screen.getByText(/Fee speed:/)).toHaveTextContent("Fee speed: Faster (higher fee)");
    expect(screen.queryByText(/above the most this wallet pays/)).toBeNull();
    unmount();

    fake.state.xmrFeeCapped = true;
    const capped = render(<App />);
    await openSection(user, "Send and receive");
    await user.click(await screen.findByRole("button", { name: "XMR" }));
    const again = within(await screen.findByRole("group", { name: "How fast should it go?" }));
    await user.click(again.getByLabelText("Faster (higher fee)"));
    await user.type(screen.getByLabelText("Their Monero address"), "5someone");
    await user.type(screen.getByLabelText(/^Amount/), "0.1");
    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(await screen.findByText(/above the most this wallet pays/)).toBeVisible();
    capped.unmount();
    fake.state.xmrFeeCapped = false;

    // Simple mode: nothing new shown, and always Normal.
    fake.state.advanced = false;
    fake.state.xmrPriority = null;
    render(<App />);
    await openSection(user, "Send and receive");
    await user.click(await screen.findByRole("button", { name: "XMR" }));
    await screen.findByLabelText("Their Monero address");
    expect(screen.queryByRole("group", { name: "How fast should it go?" })).toBeNull();
    expect(screen.queryByLabelText("Slow and cheapest")).toBeNull();
    await user.type(screen.getByLabelText("Their Monero address"), "5someone");
    await user.type(screen.getByLabelText(/^Amount/), "0.1");
    await user.click(screen.getByRole("button", { name: "Review send" }));
    expect(await screen.findByRole("heading", { name: "Check before you send" })).toBeVisible();
    expect(fake.state.xmrPriority).toBe("normal");
    expect(screen.queryByText(/Fee speed:/)).toBeNull();
  });
});

describe("XMR export (ADR 0059)", () => {
  it("asks the password, shows view-only by default, the full export only after a warning, and never copies", async () => {
    openWallet();
    Object.assign(fake.state, { advanced: true, xmrOn: true });
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("button", { name: "Home" });
    await user.click(screen.getByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Coins" }));
    const card = within(await screen.findByRole("region", { name: "Monero" }));
    await user.click(card.getByRole("button", { name: "Export Monero keys…" }));
    const ask = within(await screen.findByRole("region", { name: "Export Monero keys" }));
    // Screenshots blocked while it is open.
    await waitFor(() => expect(fake.state.xmrScreenProtected).toBe(true));
    expect(ask.getByLabelText(/View-only/)).toBeChecked();
    await user.type(ask.getByLabelText("Your wallet password"), "wrong one");
    await user.click(ask.getByRole("button", { name: "Show" }));
    expect(await ask.findByText("That password is not right.")).toBeVisible();
    await user.clear(ask.getByLabelText("Your wallet password"));
    await user.type(ask.getByLabelText("Your wallet password"), "correct horse battery");
    await user.click(ask.getByRole("button", { name: "Show" }));
    const view = within(await screen.findByRole("region", { name: "Your view-only Monero export" }));
    expect(view.getByLabelText("Private view key")).toHaveTextContent("ab".repeat(32));
    expect(view.queryByLabelText("Private spend key")).toBeNull();
    expect(view.queryByLabelText("25-word Monero seed")).toBeNull();
    // Copying is stopped.
    const copy = new Event("copy", { bubbles: true, cancelable: true });
    view.getByLabelText("Private view key").dispatchEvent(copy);
    expect(copy.defaultPrevented).toBe(true);

    // The full export: a warning to tick first, then the 25 words.
    await user.click(view.getByRole("button", { name: "Done, hide them" }));
    await user.click(card.getByRole("button", { name: "Export Monero keys…" }));
    const again = within(await screen.findByRole("region", { name: "Export Monero keys" }));
    await user.click(again.getByLabelText(/Everything/));
    expect(again.getByText(/can spend all of this XMR/)).toBeVisible();
    await user.type(again.getByLabelText("Your wallet password"), "correct horse battery");
    expect(again.getByRole("button", { name: "Show" })).toBeDisabled();
    await user.click(again.getByLabelText(/I understand/));
    await user.click(again.getByRole("button", { name: "Show" }));
    const keys = within(await screen.findByRole("region", { name: "Your Monero keys" }));
    expect(within(keys.getByLabelText("25-word Monero seed")).getAllByRole("listitem")).toHaveLength(25);
    expect(keys.getByLabelText("Private spend key")).toHaveTextContent("cd".repeat(32));

    // Save encrypted: a cloud folder is said first, saved only when asked.
    // Keys shown: no printing or saving the page, no menu.
    const print = new KeyboardEvent("keydown", { key: "p", ctrlKey: true, bubbles: true, cancelable: true });
    window.dispatchEvent(print);
    expect(print.defaultPrevented).toBe(true);
    const menu = new MouseEvent("contextmenu", { bubbles: true, cancelable: true });
    keys.getByLabelText("Private spend key").dispatchEvent(menu);
    expect(menu.defaultPrevented).toBe(true);
    await user.click(keys.getByRole("button", { name: "Save encrypted…" }));
    // The wallet password again: it wasn't kept while the keys were shown.
    await user.type(keys.getByLabelText("Your wallet password"), "correct horse battery");
    await user.type(keys.getByLabelText(/^File password/), "a file password");
    await user.type(keys.getByLabelText("The file password again"), "a file password");
    await user.click(keys.getByRole("button", { name: "Choose where to save" }));
    expect(await keys.findByText(/synced to the cloud/)).toBeVisible();
    await user.click(keys.getByRole("button", { name: "Save there anyway" }));
    expect(await keys.findByText(/Saved, encrypted/)).toBeVisible();

    // Closed: hidden, and screenshots allowed again.
    await user.click(keys.getByRole("button", { name: "Done, hide them" }));
    expect(screen.queryByLabelText("Private spend key")).toBeNull();
    await waitFor(() => expect(fake.state.xmrScreenProtected).toBe(false));
  });

  it("says plainly when this computer can't block screenshots", async () => {
    openWallet();
    Object.assign(fake.state, { advanced: true, xmrOn: true, xmrScreenWorks: false });
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("button", { name: "Home" });
    await user.click(screen.getByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "Coins" }));
    const card = within(await screen.findByRole("region", { name: "Monero" }));
    await user.click(card.getByRole("button", { name: "Export Monero keys…" }));
    expect(await screen.findByText(/can't stop screenshots of this screen/)).toBeVisible();
  });
});

describe("balance badge", () => {
  it("says the built-in node checked the balance, in full mode", async () => {
    openWallet();
    render(<App />);
    expect(await screen.findByText("Checked by this computer's own node")).toBeVisible();
  });

  it("says light mode checked the balance itself, even with no figures from nodes", async () => {
    openWallet();
    Object.assign(fake.state, { light: true, unavailable: true });
    render(<App />);
    expect(
      await screen.findByText("Checked on this computer against the chain's block headers and filters"),
    ).toBeVisible();
    expect(screen.queryByText(/not checked here/)).toBeNull();
    expect(screen.queryByText(/verified/i, { selector: ".checked" })).toBeNull();
  });

  it("claims nothing while the wallet is catching up", async () => {
    openWallet();
    fake.state.walletHeight = 100;
    render(<App />);
    await screen.findByRole("heading", { name: "You can spend now" });
    expect(screen.queryByText(/Checked/, { selector: ".checked" })).toBeNull();
  });
});

describe("network strip on Home (ADR 0096)", () => {
  it("reads rates in their own units, never added up", () => {
    expect(formatRate("3100000000000000000")).toBe("3.10 EH/s");
    expect(formatRate("2400000000000")).toBe("2.40 TH/s");
    expect(formatRate("1210000")).toBe("1.21 MH/s");
    expect(formatRate("999")).toBe("999 H/s");
    expect(formatRate("0")).toBe("0 H/s");
    // Past a JavaScript number's exact range, still right.
    expect(formatRate("123456789012345678901234")).toBe("123 ZH/s");
  });

  it("shows each lane, explains the words, and marks estimates and a lane near the cap", async () => {
    openWallet();
    render(<App />);
    const strip = within(await screen.findByRole("region", { name: "Mining power on the network" }));
    // Simple mode says in plain words what each lane is (ux-guide.md §7).
    expect(strip.getByText(/keep Keystead secure \(hashrate\)/)).toHaveTextContent(
      "SHA-256 is Bitcoin-type mining machines",
    );
    expect(strip.getByText(/keep Keystead secure/)).toHaveTextContent("RandomX is computer processors (CPU)");
    expect(strip.getByText("3.10 EH/s")).toBeVisible();
    expect(strip.getByText("Nobody mining yet")).toBeVisible();
    // RandomX: 8 blocks is an estimate, and 37 of the last 100 is near the 40 limit.
    expect(strip.getByText("RandomX", { selector: ".net-name" }).parentElement).toHaveTextContent("estimate");
    expect(strip.getByText(/37 of the last 100 blocks · near the 40 limit/)).toBeVisible();
    expect(strip.getByText("38.2%")).toBeVisible();
    // Simple mode: no block counts for ordinary lanes, no voting share.
    expect(strip.queryByText(/25 of the last 100 blocks/)).toBeNull();
    expect(strip.queryByText(/voting/)).toBeNull();
  });

  it("says the 40 limit isn't in force yet while fewer than 3 lanes are mined, instead of a warning", async () => {
    openWallet();
    fake.state.networkOverride = {
      lanes: [
        { algo: "sha256d", hashes_per_second: "0", sample_blocks: 0, blocks_of_last_100: 0 },
        { algo: "scrypt", hashes_per_second: "0", sample_blocks: 0, blocks_of_last_100: 0 },
        { algo: "randomx", hashes_per_second: "1210000", sample_blocks: 60, blocks_of_last_100: 88 },
        { algo: "kawpow", hashes_per_second: "5000000", sample_blocks: 12, blocks_of_last_100: 12 },
      ],
      cap_in_force: false,
    };
    render(<App />);
    const strip = within(await screen.findByRole("region", { name: "Mining power on the network" }));
    expect(
      strip.getByText(
        /RandomX: 88 of the last 100 blocks · the 40-block limit per kind of mining isn't in force yet\. It starts once 3 kinds each have 10 of the last 100 blocks\./,
      ),
    ).toBeVisible();
    expect(strip.queryByText(/near the 40 limit/)).toBeNull();
    expect(strip.getByText("RandomX", { selector: ".net-name" }).parentElement).not.toHaveClass("net-warn");
  });

  it("adds block counts and the voting share in Advanced mode", async () => {
    openWallet();
    fake.state.advanced = true;
    render(<App />);
    const strip = within(await screen.findByRole("region", { name: "Mining power on the network" }));
    expect(strip.getByText(/25 of the last 100 blocks/)).toBeVisible();
    expect(strip.getByText(/36\.5% voting/)).toBeVisible();
    expect(strip.getByText(/merge-mined/)).toBeVisible();
  });
});

describe("other coins in Activity", () => {
  it("counts only what left or reached the wallet, never change coming back", () => {
    const base = { txid: "aa", fee: null, confirmations: 1, time: 1, can_speed_up: false, confirming: false };
    expect(coinNet({ ...base, sent: "0.0015", received: "0.0005" })).toEqual({ out: true, amount: "0.001" });
    expect(coinNet({ ...base, sent: "0", received: "0.01" })).toEqual({ out: false, amount: "0.01" });
    expect(coinNet({ ...base, sent: "1.5", received: "0" })).toEqual({ out: true, amount: "1.5" });
    // SOL has 9 decimals.
    expect(coinNet({ sent: "0", received: "0.500000001" }, 9)).toEqual({ out: false, amount: "0.500000001" });
    expect(coinNet({ sent: "1.000005", received: "0" }, 9)).toEqual({ out: true, amount: "1.000005" });
  });

  it("the coin pages' own history counts a payment without its change", async () => {
    openWallet();
    // 0.0015 in, 0.0005 back as change: 0.001 paid (fee included).
    const paid = {
      txid: "cc".repeat(32),
      sent: "0.0015",
      received: "0.0005",
      fee: "0.00000282",
      confirmations: 3,
      time: 1791849700,
      can_speed_up: false,
      confirming: false,
    };
    const running = {
      available: true,
      enabled: true,
      running: true,
      spendable: "0.05",
      not_spendable_yet: "0",
      incoming: "0",
      change: "0",
      maturing: "0",
      confirming: "0",
      confirming_words: "",
      confirmations_needed: 3,
      tip_height: 200,
      sync: "ok",
      sync_words: "Up to date.",
      price_usd: null,
      price_fresh: false,
      network: "regtest",
    } as BtcStatus;
    for (const coin of [BITCOIN, LITECOIN]) {
      const { unmount } = render(
        <Bitcoin
          status={running}
          advanced={false}
          coin={{
            ...coin,
            history: () =>
              Promise.resolve([
                paid,
                { ...paid, txid: "cd".repeat(32), sent: "0", received: "0.02", confirmations: 1, confirming: true },
              ]),
          }}
          onSend={() => undefined}
          onReceive={() => undefined}
        />,
      );
      expect(await screen.findByText(`Sent 0.001 ${coin.ticker}`)).toBeVisible();
      expect(screen.getByText(/Confirming \(1 of 3 blocks\)/)).toBeVisible();
      expect(screen.queryByText(/0\.0015/)).toBeNull();
      unmount();
    }
  });

  it("lists Bitcoin and Litecoin payments beside KSTD's, named, filtered and opening their coin", async () => {
    openWallet();
    Object.assign(fake.state, { btcOn: true, ltcOn: true, btcSent: true, ltcSent: true });
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Home");
    const activity = within(
      (await screen.findByRole("heading", { name: "Activity" })).parentElement as HTMLElement,
    );
    const btc = await activity.findByRole("button", { name: /^Sent BTC.*minus 0\.001 BTC/ });
    expect(btc).toHaveTextContent("Waiting for confirmation");
    // In a block but not yet deep enough to spend: never "Confirmed".
    const shallow = activity.getByRole("button", { name: /^Received BTC.*plus 0\.02 BTC/ });
    expect(shallow).toHaveTextContent("Confirming");
    expect(shallow).not.toHaveTextContent("Confirmed");
    expect(activity.getByRole("button", { name: /^Sent LTC.*minus 0\.5 LTC/ })).toBeVisible();
    // KSTD's own rows are still there.
    expect(activity.getAllByText("Mined", { selector: "strong" })).toHaveLength(2);

    // The filters apply to every coin.
    const show = within(activity.getByRole("group", { name: "Show" }));
    await user.click(show.getByRole("button", { name: "Received" }));
    expect(activity.queryByRole("button", { name: /^Sent BTC/ })).toBeNull();
    await user.click(show.getByRole("button", { name: "Mining" }));
    expect(activity.queryByRole("button", { name: /^Sent LTC/ })).toBeNull();
    await user.click(show.getByRole("button", { name: "Sent" }));
    expect(activity.getByRole("button", { name: /^Sent BTC/ })).toBeVisible();

    // Opening one goes to that coin's page, where it can be sped up.
    await user.click(activity.getByRole("button", { name: /^Sent BTC/ }));
    expect(await screen.findByRole("heading", { name: "Bitcoin", level: 1 })).toBeVisible();
  });

  it("speeds up a Litecoin payment from its page, as Bitcoin's (ADR 0117, LTC speed-up)", async () => {
    openWallet();
    Object.assign(fake.state, { ltcOn: true, ltcSent: true });
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Home");
    const activity = within(
      (await screen.findByRole("heading", { name: "Activity" })).parentElement as HTMLElement,
    );
    await user.click(await activity.findByRole("button", { name: /^Sent LTC/ }));
    expect(await screen.findByRole("heading", { name: "Litecoin", level: 1 })).toBeVisible();
    await user.click(await screen.findByRole("button", { name: "Speed up" }));
    await waitFor(() => expect(fake.state.ltcSpedUp).toBe("ee".repeat(32)));
    expect(fake.state.btcSpedUp).toBeNull();
  });

  it("lists every SOL transaction with its amount, and says what couldn't be checked", async () => {
    openWallet();
    const sol = (txid: string, sent: string, received: string, more: { failed?: boolean; other?: boolean } = {}) => ({
      txid,
      sent,
      received,
      fee: sent === "0" ? null : "0.000005",
      confirmations: 1,
      time: 1791849700,
      can_speed_up: false,
      confirming: false,
      failed: false,
      other: false,
      ...more,
    });
    Object.assign(fake.state, {
      solOn: true,
      solHistory: {
        items: [
          sol("aa", "0", "0.5"),
          sol("bb", "1.25", "0", { other: true }),
          sol("cc", "0.000005", "0", { failed: true }),
        ],
        sync: "disagree",
        sync_words: "Some Solana payments couldn't be checked because servers disagree.",
        incomplete: true,
        notes: ["1 older Solana payment can't be shown: Solana's servers no longer keep it."],
      },
    });
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Home");
    const activity = within(
      (await screen.findByRole("heading", { name: "Activity" })).parentElement as HTMLElement,
    );
    expect(await activity.findByRole("button", { name: /^Received SOL.*plus 0\.5 SOL \(Solana\)/ })).toBeVisible();
    // Never money moving without a figure, whatever the transaction was.
    expect(activity.getByRole("button", { name: /^Other Solana activity SOL.*minus 1\.25 SOL/ })).toBeVisible();
    expect(activity.getByRole("button", { name: /^Failed Solana payment SOL.*minus 0\.000005 SOL/ })).toBeVisible();
    // What was agreed is shown, with a line for what wasn't.
    expect(activity.getByText("Some Solana payments couldn't be checked because servers disagree.")).toBeVisible();
    expect(activity.getByText(/1 older Solana payment can't be shown/)).toBeVisible();

    const show = within(activity.getByRole("group", { name: "Show" }));
    await user.click(show.getByRole("button", { name: "Received" }));
    expect(activity.queryByRole("button", { name: /^Other Solana activity/ })).toBeNull();
    await user.click(show.getByRole("button", { name: "All" }));

    await user.click(activity.getByRole("button", { name: /^Received SOL/ }));
    expect(await screen.findByRole("heading", { name: "Solana", level: 1 })).toBeVisible();

    // The Solana page has its own history, as Bitcoin's page does.
    const page = within(
      (await screen.findByRole("heading", { name: "Solana history" })).parentElement as HTMLElement,
    );
    expect(await page.findByText("Received 0.5 SOL")).toBeVisible();
    expect(page.getByText("Other Solana activity: −1.25 SOL")).toBeVisible();
    expect(page.getByText("Failed Solana payment: 0.000005 SOL fee")).toBeVisible();
    expect(page.getByText("Some Solana payments couldn't be checked because servers disagree.")).toBeVisible();
    expect(page.getByText(/1 older Solana payment can't be shown/)).toBeVisible();
    expect(page.getByText(/still being checked/)).toBeVisible();
    expect(page.queryByText("No SOL payments yet.")).toBeNull();
  });

  it("shows Ethereum, USDC and Monero payments in Activity beside the others", async () => {
    openWallet();
    const eth = (more: Partial<EthHistoryItem>): EthHistoryItem => ({
      id: `0x${"ab".repeat(32)}`,
      asset: "ETH",
      direction: "sent",
      amount: "0.01",
      counterparty: "0x6Fac4D18c912343BF86fa7049364Dd4E424Ab9C0",
      fee: "0.0002",
      fee_is_max: false,
      status: "final",
      status_words: "Final",
      block: 7000000,
      time: 1791849700,
      time_estimated: false,
      derived: false,
      ...more,
    });
    const xmr = (more: Partial<XmrHistoryItem>): XmrHistoryItem => ({
      txid: "aa".repeat(32),
      outgoing: false,
      amount: "1.5",
      fee: null,
      at_most: false,
      height: 2240000,
      confirmations: 301,
      needed: 10,
      state: "done",
      miner: false,
      unlock_block: null,
      unlock_time: null,
      about_time: 1791849600,
      ...more,
    });
    Object.assign(fake.state, {
      ethOn: true,
      ethHistory: {
        items: [
          eth({}),
          eth({ id: `0x${"cd".repeat(32)}`, asset: "USDC", direction: "received", amount: "25", fee: null, time_estimated: true }),
          eth({ id: "balance-7000100", direction: "received", amount: "0.2", fee: null, counterparty: null, derived: true }),
          eth({ id: `0x${"ef".repeat(32)}`, status: "failed", status_words: "Failed", fee: "0.0003" }),
        ],
        sync: "ok",
        sync_words: "",
        incomplete: false,
        notes: [],
      },
      xmrOn: true,
      xmrNeedsStart: false,
      xmrRingRetry: false,
      xmrHistory: [
        xmr({}),
        xmr({ txid: "bb".repeat(32), outgoing: true, amount: "0.25", fee: "0.0001", state: "pending", height: null, confirmations: 0, about_time: null }),
      ],
    });
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Home");
    const activity = within(
      (await screen.findByRole("heading", { name: "Activity" })).parentElement as HTMLElement,
    );
    expect(await activity.findByRole("button", { name: /^Sent ETH.*minus 0\.01 ETH \(Ethereum\)/ })).toBeVisible();
    expect(activity.getByRole("button", { name: /^Received USDC.*About .*plus 25 USDC \(USD Coin\)/ })).toBeVisible();
    expect(activity.getByRole("button", { name: /^Received ETH.*plus 0\.2 ETH/ })).toBeVisible();
    // A payment that failed shows only the fee it cost.
    expect(activity.getByRole("button", { name: /^Failed payment ETH.*Not sent.*minus 0\.0003 ETH/ })).toBeVisible();
    expect(activity.getByRole("button", { name: /^Received XMR.*About .*Confirmed.*plus 1\.5 XMR \(Monero\)/ })).toBeVisible();
    // Not in a block yet: on top, waiting.
    const rows = activity.getAllByRole("button", { name: /XMR|ETH|USDC/ });
    expect(rows[0]).toHaveAccessibleName(/^Sent XMR.*Waiting for confirmation.*minus 0\.25 XMR/);

    const show = within(activity.getByRole("group", { name: "Show" }));
    await user.click(show.getByRole("button", { name: "Received" }));
    expect(activity.queryByRole("button", { name: /^Sent ETH/ })).toBeNull();
    expect(activity.getByRole("button", { name: /^Received XMR/ })).toBeVisible();
    await user.click(show.getByRole("button", { name: "All" }));

    await user.click(activity.getByRole("button", { name: /^Received XMR/ }));
    expect(await screen.findByRole("heading", { name: "Monero history" })).toBeVisible();
  });

  it("the Solana page says no payments only when the history was checked", async () => {
    openWallet();
    Object.assign(fake.state, {
      solOn: true,
      solHistory: { items: [], sync: "ok", sync_words: "", incomplete: false, notes: [] },
    });
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Home");
    await user.click(await screen.findByRole("button", { name: "Open Solana" }));
    const page = within(
      (await screen.findByRole("heading", { name: "Solana history" })).parentElement as HTMLElement,
    );
    expect(await page.findByText("No SOL payments yet.")).toBeVisible();
  });

  it("says why SOL's list is empty rather than showing nothing", async () => {
    openWallet();
    Object.assign(fake.state, { solOn: true });
    const user = userEvent.setup();
    render(<App />);
    await openSection(user, "Home");
    const activity = within(
      (await screen.findByRole("heading", { name: "Activity" })).parentElement as HTMLElement,
    );
    expect(await activity.findByText("Asking Solana servers for your history…")).toBeVisible();
  });
});

describe("updates and team announcements", () => {
  async function openSettings(user: ReturnType<typeof userEvent.setup>) {
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await user.click(await screen.findByRole("tab", { name: "About & updates" }));
    return within(await screen.findByRole("region", { name: "Updates" }));
  }

  it("shows this build's version, and says why updates are off when the build has no release key", async () => {
    openWallet();
    const user = userEvent.setup();
    render(<App />);
    const card = await openSettings(user);
    expect(await card.findByText("Keystead 0.4.1 · test network")).toBeVisible();
    expect(card.getByText(/switch on once this build has the team's release key/)).toBeVisible();
    expect(card.getByRole("button", { name: "Check now" })).toBeDisabled();
    expect(card.getByRole("checkbox", { name: "Check for updates automatically" })).toBeDisabled();
  });

  it("installs only after the user confirms, with the pause said first", async () => {
    openWallet();
    fake.state.updateConfigured = true;
    fake.state.updateReady = true;
    const user = userEvent.setup();
    render(<App />);
    const card = await openSettings(user);
    expect(await card.findByText(/Version 0.4.2 is ready. Signed by the Keystead team · signature checked ✓/)).toBeVisible();
    expect(card.getByText(/Chat channels open\./)).toBeVisible();
    await user.click(card.getByRole("button", { name: "Update now" }));
    const confirm = within(card.getByRole("alertdialog", { name: /Update to Keystead 0.4.2/ }));
    expect(confirm.getByText(/Mining and staking votes pause/)).toBeVisible();
    expect(fake.calls).not.toContain("updateInstall");
    await user.click(confirm.getByRole("button", { name: "Not now" }));
    expect(fake.calls).not.toContain("updateInstall");
    await user.click(card.getByRole("button", { name: "Update now" }));
    await user.click(card.getByRole("button", { name: "Update and restart" }));
    expect(fake.calls).toContain("updateInstall");
  });

  it("checks on request and turns the automatic check off", async () => {
    openWallet();
    fake.state.updateConfigured = true;
    const user = userEvent.setup();
    render(<App />);
    const card = await openSettings(user);
    expect(await card.findByText(/Up to date\. Checked 2 min ago\./)).toBeVisible();
    await user.click(card.getByRole("button", { name: "Check now" }));
    expect(fake.calls).toContain("updateCheck");
    const auto = card.getByRole("checkbox", { name: "Check for updates automatically" });
    expect(auto).toBeChecked();
    await user.click(auto);
    expect(fake.state.updateAutoCheck).toBe(false);
  });

  it("shows important messages on every screen and info only on Home, as plain text", async () => {
    openWallet();
    fake.state.announcements = [
      { id: 1, level: "important", text: "Version 0.4.2 fixes a sync bug. <b>Update</b> soon.", issued: 1, expires: 9e9, dismissable: false, can_update_now: true },
      { id: 2, level: "info", text: "Testnet restarts on Friday.", issued: 1, expires: 9e9, dismissable: true, can_update_now: false },
    ];
    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByText(/Version 0.4.2 fixes a sync bug\. <b>Update<\/b> soon\./)).toBeVisible();
    expect(screen.getByText(/Testnet restarts on Friday\./)).toBeVisible();
    await openSection(user, "Mine");
    expect(screen.getByText(/fixes a sync bug/)).toBeVisible();
    expect(screen.queryByText(/Testnet restarts on Friday/)).toBeNull();
    await openSection(user, "Home");
    await user.click(await screen.findByRole("button", { name: "Dismiss this message" }));
    expect(screen.queryByText(/Testnet restarts on Friday/)).toBeNull();
    expect(fake.calls).toContain("dismissAnnouncement");
    // Update now opens Settings → Updates; it never installs by itself.
    await user.click(screen.getByRole("button", { name: "Update now" }));
    expect(await screen.findByRole("region", { name: "Updates" })).toBeVisible();
    expect(fake.calls).not.toContain("updateInstall");
  });

  it("warns on every screen when most of the network runs rules this version doesn't know", async () => {
    openWallet();
    fake.state.networkWarning = "Most of the network runs a newer version: update to stay on the same chain.";
    render(<App />);
    expect(await screen.findByText(/Most of the network runs a newer version/)).toBeVisible();
  });

  it("puts a critical message in front of the wallet until the user chooses", async () => {
    openWallet();
    fake.state.announcements = [
      { id: 3, level: "critical", text: "A security fix is out. Update before sending.", issued: 1, expires: 9e9, dismissable: false, can_update_now: true },
    ];
    const user = userEvent.setup();
    render(<App />);
    const notice = within(await screen.findByRole("alertdialog", { name: "Please update Keystead" }));
    expect(notice.getByText("A security fix is out. Update before sending.")).toBeVisible();
    await user.click(notice.getByRole("button", { name: "Remind me later" }));
    expect(screen.queryByRole("alertdialog", { name: "Please update Keystead" })).toBeNull();
  });

  it("opens Settings from an update notification", async () => {
    openWallet();
    fake.state.notices = [{ id: 9, time: 1791849700, kind: "update", title: "Update ready: Keystead 0.4.2", body: "Signed by the Keystead team. Signature checked ✓", read: false }];
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Notifications (1)" }));
    await user.click(await screen.findByRole("button", { name: "Open Settings" }));
    expect(await screen.findByRole("region", { name: "Updates" })).toBeVisible();
  });
});
