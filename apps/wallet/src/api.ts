// The only place the interface talks to the Rust side. Everything that
// comes back is display data; private keys never cross this boundary.
import type { MiningPool } from "./screens/soon/MiningPools.data";
import { invoke } from "@tauri-apps/api/core";
import { messages } from "./i18n";
import type { Frame } from "./qrPixels";

export type Status = {
  network: string;
  wallet_exists: boolean;
  unlocked: boolean;
  backup_confirmed: boolean;
  preferences: Preferences;
  /** Family recovery is offered (test networks only until audited). */
  family_available: boolean;
  /** The mode running now (ADR 0034). */
  mode: Mode;
  /** Hash locks are active on this network (ADR 0088): Swap is live, not
   * "Coming soon" (mainnet until its genesis sets the height). */
  swaps_live: boolean;
  /** The custodial market is open for trading (ADR 0103): Swap's market
   * method and Trade are live, not "Coming soon". */
  market_open: boolean;
  /** Mainnet with no wallet yet, and a testnet wallet on this computer:
   * the first screen says how to open it (1.0.0 starts on mainnet). */
  testnet_wallet_here: boolean;
};

/** The family split; holds no secret. */
export type FamilyInfo = {
  threshold: number;
  count: number;
  created_at: number;
  holders: { name: string; given: boolean }[];
  /** Page files still saved on this computer. */
  files: string[];
};

export type Connection = "ok" | "syncing" | "offline" | "stuck";

export type PendingLimits = {
  daily_limit: string | null;
  large_send: string | null;
  effective_at: number;
};

/** One set of limits; null meaning no limit / never wait. */
export type LimitsInfo = {
  daily_limit: string | null;
  large_send: string | null;
  left_today: string | null;
  pending: PendingLimits | null;
};

/** The dollar limits, with the price feed they count by (ADR 0090 #12). */
export type UsdLimitsInfo = LimitsInfo & {
  /** `left_today` couldn't be counted just now (a coin was busy syncing):
   * ask again shortly. It doesn't mean "no limit". */
  left_today_busy: boolean;
  price_feed: boolean;
  /** A switch-off waiting out its 24 hours. */
  price_feed_off_at: number | null;
};

/**
 * Spending-safety settings: the KSTD limits (amounts in KSTD) at the top
 * level, and `usd`, the wallet-wide limits in whole dollars across every coin
 * with a price (ADR 0090 #11).
 */
export type SafetyInfo = LimitsInfo & {
  usd: UsdLimitsInfo;
  paused: boolean;
  /** Null while the pause waits for the next sync. */
  paused_until: number | null;
  phrase_checked_at: number | null;
};

/** A notification raised by the wallet itself. Security ones are always on. */
export type Notice = {
  id: number;
  time: number;
  kind: "received" | "reward" | "security" | "chat" | "swap" | "update";
  title: string;
  body: string;
  read: boolean;
};

/** What a payment link asks for; the note is already safe to show. */
export type LinkRequest = {
  address: string;
  amount: string | null;
  message: string | null;
  /** The note looks like a scam: the warning in plain words (wallet-safety.md Part 2). */
  warning: string | null;
};

export type TextSize = "normal" | "large" | "larger";
/** Light, dark, or as the computer is set. */
export type Theme = "system" | "light" | "dark";
/** Display choices only: a mode changes what is shown, never what is allowed. */
export type Preferences = {
  advanced: boolean;
  text_size: TextSize;
  notify_received: boolean;
  notify_rewards: boolean;
  /** Amounts in notifications (off: they can show on a locked screen). */
  notify_amounts: boolean;
  /** Chat notifications (who wrote, never what). */
  notify_chat: boolean;
  high_contrast: boolean;
  theme: Theme;
  /** False until the user has been through the preferences step once. */
  chosen: boolean;
};

/** Chat on this device (ADR 0039). Problems are plain words. */
/** Someone in the address book (ADR 0095): a name the user typed, local only. */
export type ContactItem = { address: string; name: string };

/** One of this wallet's receive addresses that has been handed out. */
export type OwnAddressItem = {
  address: string;
  label: string | null;
  paid: boolean;
  /** The one Receive shows now. */
  current: boolean;
};

export type ChatStatus = {
  ready: boolean;
  /** No chat here yet: bring it back from relays, or start fresh. */
  can_set_up: boolean;
  name: string;
  relays: string[];
  needs_relays: boolean;
  /** This network's relays run by the Keystead project, labelled so (ADR 0094). */
  project_relays: string[];
  problems: string[];
  last_sync: number | null;
  backed_up: number | null;
  /** Another chat of this wallet, started on another device, holds some of our relays. */
  other_chat_elsewhere: boolean;
};

/** Names are theirs (untrusted) and already safe to show as plain text. */
export type ChatContact = {
  id: number;
  name: string;
  confirmed: boolean;
  needs_reconnect: boolean;
  /** Restored: chat is starting again with them on its own, waiting for their answer. */
  reconnecting: boolean;
  /** Started again a while ago and still no answer: an invite may be the way. */
  no_answer: boolean;
  pending: number;
  waiting: number;
  unread: number;
  safety_code: string;
};

export type ChatMessage = {
  /** Names a request for money when paying it. */
  id: string;
  outgoing: boolean;
  sent_at: number;
  stored_at: number;
  kind: "text" | "payment_request" | "paid";
  text: string;
  coin: string | null;
  amount: string | null;
  address: string | null;
  /** A request this wallet can pay; the send review checks it again. */
  payable: boolean;
  /** A request from them already paid from here (and they were told). */
  answered: boolean;
  /** Their request's note looks like a scam: the warning in plain words. */
  warning: string | null;
};

/** A request for money in chat being paid: who asked, and which message. */
export type ChatPayment = { contact: number; message: string; name: string };

/**
 * A group (ADR 0044, 0045). Names (the group's, its admin's and its
 * members') are theirs: untrusted, already safe to show as plain text.
 */
export type ChatGroup = {
  id: number;
  name: string;
  /** You run it. */
  admin: boolean;
  /** The contact who runs it ("" when you do). */
  admin_name: string;
  state: "invited" | "joining" | "joined" | "removed" | "left";
  members: ChatGroupMember[];
  /** You run it: invited, not answered yet. */
  invited: number;
  /** You run it, and it came back from your backup: check who's in it first. */
  needs_check: boolean;
  unread: number;
  /** Messages waiting for a member whose app hasn't connected yet. */
  waiting: number;
};

export type ChatGroupMember = {
  /** Names them to chatGroupRemove (not a key). */
  id: string;
  name: string;
  contact: number | null;
  admin: boolean;
  you: boolean;
  /** Your app and theirs are connected. */
  linked: boolean;
  safety_code: string;
};

export type ChatGroupMessage = {
  id: string;
  outgoing: boolean;
  /** Who wrote it ("" for you, or someone no longer in it). */
  from: string;
  member: string;
  sent_at: number;
  stored_at: number;
  text: string;
};

/** One swap (ADR 0088, 0090): `status` and `deadline` are plain words from
 * Rust, shown as they are. */
export type SwapItem = {
  counter: number;
  role: "maker" | "taker";
  give: string;
  give_amount: string;
  get: string;
  get_amount: string;
  /** "open", "swapped", "refunded", "nothing_locked" or "lost". */
  state: "open" | "swapped" | "refunded" | "nothing_locked" | "lost";
  /** Where it stands, in plain words. Shown verbatim. */
  status: string;
  /** "Keep Keystead open until about 9:40 pm tomorrow (in 26 hours)", while
   * the app is needed. Shown verbatim. */
  deadline: string | null;
  act_by: number | null;
  restored: boolean;
  problem: string | null;
  created: number;
};

/** Open swaps that need the app (the tray and the quit warning). */
export type SwapHold = { open: number; until: string };

/** The "Post an offer" form. Amounts are decimal text. */
export type OfferDraft = {
  /** The poster gives KSTD (else gets it). */
  sell_kstd: boolean;
  coin: "btc" | "ltc";
  kstd_amount: string;
  coin_amount: string;
  /** 1 to 168. */
  hours: number;
};

/** An offer on the self-custody swap board, from the viewer's side (they
 * would be the taker). Its posting fee was checked on chain in Rust. */
export type SwapOfferItem = {
  id: string;
  coin: "BTC" | "LTC";
  maker_gives_kstd: boolean;
  you_get: string;
  you_get_amount: string;
  you_pay: string;
  you_pay_amount: string;
  /** "1 KSTD = 0.0000214 BTC". */
  rate: string;
  /** "in 2 days". */
  expires: string;
  expires_at: number;
  /** The first 12 hex characters of the offer's own key. */
  maker: string;
  /** Its maker's wallet was heard from in the last few minutes. */
  online: boolean;
  mine: boolean;
  can_accept: boolean;
  why_not: string | null;
};

/** An accept of the user's offer, for the maker's confirm. */
export type OfferAcceptItem = {
  id: string;
  at: number;
  /** "in 8 minutes": when it lapses unconfirmed. */
  lapses: string;
  ok: boolean;
  why_not: string | null;
};

/** The user's own offer. */
export type MyOffer = {
  state: "paying" | "posted" | "started" | "withdrawn" | "expired";
  status: string;
  offer: SwapOfferItem | null;
  accepts: OfferAcceptItem[];
  problem: string | null;
};

/** The swap board as the Swap screen shows it. */
export type SwapBoardView = {
  /** Posting and accepting work here. */
  available: boolean;
  note: string | null;
  problem: string | null;
  /** The posting fee in force, in KSTD ("0.01"). */
  fee: string;
  offers: SwapOfferItem[];
  mine: MyOffer | null;
};

/** An official Keystead channel (WIRING.md, "Chat: official channels"). */
export type Channel = {
  /** "dev", "general", "ideas" or "requests". */
  id: string;
  name: string;
  sub: string;
  /** "team": only the team posts (checked in Rust); "open": anyone may. */
  kind: "team" | "open";
  can_post: boolean;
  can_vote: boolean;
  /** Posts that came in since it was last opened, this session. */
  unread: number;
  /** Why it isn't open in this version or setup (shown as "Coming soon"). */
  note: string | null;
  /** What's wrong right now (relays not answering); the channel still works. */
  problem: string | null;
};

/** A post in a channel: its signature already checked in Rust. */
export type ChannelMessage = {
  /** What a vote names. */
  id: string;
  /** "Keystead team" only when the team key signed it; "You"; or "Member" and a short code. */
  author: string;
  team: boolean;
  mine: boolean;
  /** Plain text, already made safe to show. */
  text: string;
  time: number;
  /** Different people who voted for it; null where there are no votes. */
  votes: number | null;
  my_vote: boolean;
};

/** Public keys and addresses only. */
export type ChatInvite = { link: string; qr: boolean[][]; expires: number };
export type ChatAccepted = { contact: number; already: string | null };
export type ChatRestored = { restored: boolean; contacts: number; problems: string[] };

/** Amounts are exact decimal KSTD strings, e.g. "3.46104452". */
export type Overview = {
  /** spendable + not_spendable_yet. */
  balance: string;
  /** What can be sent right now. Show this first. */
  spendable: string;
  /** Not usable right now: maturing + pending_change + incoming + staked + unlocking. */
  not_spendable_yet: string;
  /** Locked in staking by the user's own choice. */
  staked: string;
  /** Unstaked, waiting out the unlock delay. */
  unlocking: string;
  /** Payments from others on their way, not yet in a block. */
  incoming: string;
  maturing: string;
  pending_change: string;
  wallet_height: number;
  chain_height: number;
  peers: number;
  connection: Connection;
  /** Unix seconds of the newest block the node has. */
  last_block_time: number;
  /** The encrypted spending-safety record could not be read. */
  safety_problem: boolean;
  /** The user has proven they have the recovery words at least once. */
  phrase_checked: boolean;
  /** Null when unavailable (see `figures`). */
  liquidity_pool_total: string | null;
  dev_fund_total: string | null;
  /** Yearly staking yield right now, percent, e.g. "35.00". "0.00" while voting is off. */
  staking_apr: string | null;
  /** The money is spread over more coins than one payment can hold: offer to combine them. */
  combine_suggested: boolean;
  /** Where the three figures above come from (ADR 0034). */
  figures: Figures;
  mode: Mode;
  /** Light mode: nodes not used because their key changed (ADR 0043). */
  key_changed_nodes: number;
  /** Light mode: what this app checked about stakes and votes itself (header-v4 §4). Null in full mode. */
  stake_check: StakeCheck | null;
  /**
   * How this computer checked the balance (null while catching up, offline or
   * stuck). Light mode's balance is checked here, never "verified" (ADR 0034).
   */
  balance_check: "own_node" | "light_checked" | "light_work_only" | null;
  /** The network strip (ADR 0096); null while no header can be read. */
  network: NetworkStrip | null;
  /**
   * Mining and staking rewards received in the last 24 hours and 7 days
   * (rolling), summed by the wallet over all its history: in blocks only,
   * maturing ones included, cancelled ones not. "0" when none.
   */
  earned_24h: string;
  earned_7d: string;
  /** Full mode: a branch finalised history that conflicts with this node's (finality.md §9 rule 6). */
  finality_conflict: boolean;
  /** Full mode: minutes the chain's block times trail real time, when that warns. */
  clock_lag_minutes: number | null;
  /** Full mode: offline longer than finality's weak-subjectivity period (finality.md §9, F3). */
  offline_too_long: boolean;
};

/** Light mode's own checking of stakes and votes (header-v4 §4). */
export type StakeCheck = {
  /**
   * "verified": every block followed had its stakers' votes checked here.
   * "work_only": followed after a long time away without enough independent
   * nodes agreeing, so only mining was checked from `work_only_from`.
   */
  label: "verified" | "work_only";
  work_only_from: number | null;
  /** "heavier_pending": a heavier branch waits for checks; "needs_approval": see `approval`. */
  branch: "up_to_date" | "heavier_pending" | "needs_approval";
  pending_height: number | null;
  approval: ForkApproval | null;
  /** The network may use a rule this version doesn't know (from this height): update the app. */
  upgrade_from: number | null;
  /** The app's starting checkpoint is over 90 days old: update the app. */
  checkpoint_outdated: boolean;
  /** Where checking started, if not the first block. */
  started_from: number | null;
};

/** A deep reorganisation the user must approve before the app follows it (header-v4 §4.5). */
export type ForkApproval = {
  fork: string;
  fork_height: number;
  tip: string;
  tip_height: number;
  /** "too_deep": `blocks` would be undone; "too_far_past_fork": the branch runs `blocks` past the split. */
  reason: "too_deep" | "too_far_past_fork";
  blocks: number;
};

/** What "Full history (CSV)" saved (app-core's history_csv.rs). */
export type HistoryExport = {
  /** The file's name, without its folder. */
  file: string;
  rows: number;
  /** A coin passed the row bound: payments before this UTC date aren't all in the file. */
  complete_from: string | null;
  /** Coins (or payments) not in the file, and why, in plain words. */
  left_out: string[];
};

/** A block in the Explorer (app-core's read-only `explorer.rs`, ADR 0097). */
export type ExplorerBlock = {
  height: number;
  hash: string;
  /** "SHA-256", "Scrypt", "RandomX" or "KawPow". */
  lane: string;
  /** How its work was proven ("Native CPU", "Merged with Monero", …); null in light mode. */
  source: string | null;
  /** The votes the next block carried on it; null when none yet, or in light mode. */
  votes: { approve: number; of: number } | null;
  status: "Confirming" | "Final" | "Rejected by vote";
};

export type ExplorerBlocks = { light: boolean; blocks: ExplorerBlock[] };

/** A search's answer, read in Rust: a block, or a sentence why there is none. */
export type ExplorerLookup = { light: boolean; block: ExplorerBlock | null; message: string | null };

/** Whether other nodes can reach this computer's node (owner, 2026-12-09). */
export type Reachability = {
  /** This wallet runs a full node set to accept connections. */
  accepting: boolean;
  /** What a seed found when it tried to connect back; null: not known yet. */
  reachable: boolean | null;
  /** The P2P port a router or firewall must let in. */
  port: number;
  /** Windows: whether Keystead's firewall rule exists; null elsewhere. */
  firewall_rule: boolean | null;
};

/** The Explorer's Network panel: the public API's node counts, checked for
 * shape in Rust; the server's word, not verified (docs/design/network-stats.md). */
export type NetworkStats = {
  /** The UTC day the node counts cover, "2026-12-09". */
  day: string;
  /** The community's nodes (everyone but the project). */
  nodes: number;
  /** The project's own nodes, counted apart. */
  founder: number;
  seeds: number;
  /** Biggest first; "other" for countries under 3 nodes. */
  countries: { code: string; count: number }[];
  versions: { version: string; share_bp: number }[];
  active_addresses: number | null;
  unspent_stakes: number | null;
};

export type ExplorerSummary = {
  light: boolean;
  /** Blocks below it are final; 0 before anything is. */
  final_height: number;
  /** Exact decimal KSTD strings. */
  issued: string | null;
  cap: string;
  dev_fund: string | null;
  /** Where issued and dev_fund come from. */
  figures: Figures;
  next_halving_height: number;
  next_halving_about: string;
  lane_share: { lane: string; percent: number }[];
};

/** One mining lane's rate, worked out here from checked headers (ADR 0096). */
export type LaneRate = {
  algo: "sha256d" | "scrypt" | "randomx" | "kawpow" | string;
  /** Attempts per second, a whole number as text (can pass a JS number's range). */
  hashes_per_second: string;
  /** Blocks the rate comes from; under 10 it is an estimate. */
  sample_blocks: number;
  /** This lane's blocks among the last 100 (the cap is 40). */
  blocks_of_last_100: number;
};

/** Home's network strip: each lane's rate and the staked and voting shares. */
export type NetworkStrip = {
  lanes: LaneRate[];
  /** Hundredths of a percent of coins issued so far; null when not known. */
  staked_share_bp: number | null;
  voting_share_bp: number | null;
  shares_from: Figures;
  /** The 40-of-100 cap is in force for the next block (ADR 0056): only then
   * is a lane near 40 near a limit. */
  cap_in_force: boolean;
  /** The cap's figures, from the rule: 40 blocks; in force once 3 lanes each
   * have 10 of the last 100. */
  cap_limit: number;
  cap_active_algos: number;
  cap_active_blocks: number;
};

/** "full": the app's own node. "light": other people's nodes (ADR 0034). */
export type Mode = "full" | "light";
/**
 * Chain-wide figures: "verified" by the built-in node, reported alike by
 * several "nodes" (light mode, unchecked), or "unavailable".
 */
export type Figures = "verified" | "nodes" | "unavailable";
/** Saved connection settings; they apply after a restart. */
export type ConnectionSettings = {
  mode: Mode;
  nodes: string[];
  /** Full mode: other nodes may connect and pass this address on (ADR 0084). */
  accept_connections?: boolean;
  /** While accepting, don't ask the router for a port (UPnP, ADR 0113). */
  upnp_off?: boolean;
  /** Full mode: tell a seed server once a day that this node is online, for
   * the network page's count (docs/design/network-stats.md). On unless off. */
  count_in_stats?: boolean;
};

export type ReceiveInfo = { address: string; qr: boolean[][] };
/** A new wallet's first Bitcoin sync, while it runs (BTC review B-2): a normal wait. */
export type GettingReady = { checked: number; of_about: number; secs_left: number };
export type AddressCheck = { valid: boolean; problem: string | null };
export type SendPreview = {
  address: string;
  amount: string;
  fee: string;
  total: string;
  new_recipient: boolean;
  lookalike_of: string | null;
  /** The name this address has in the address book, if it is there. */
  to_name: string | null;
  /** Large and to a new address: nothing was signed; it can only be scheduled. */
  needs_wait: boolean;
  /** Fee rate actually paid, base units per byte (0 when nothing was signed). */
  fee_per_byte: number;
  /** The fee is more than a tenth of the amount. */
  high_fee: boolean;
  /** Coins chosen by hand; 0 when chosen automatically. */
  coins_chosen: number;
  /** Choices were made but the payment must wait: they will not be kept. */
  choices_dropped: boolean;
  /** Also spends money from a dropped payment, so that one can never go through too. */
  cancels_dropped: boolean;
  /** Combining small coins: how many become one (0 for a payment). The money stays in the wallet. */
  combines: number;
  /** An inheritance-plan move within the wallet, or null for a payment. */
  inheritance?: "start" | "refresh" | "end" | "leftovers" | "claim" | null;
};

/** Inheritance plans (ADR 0051). Codes are public; amounts in KSTD. */
export type InheritanceInfo = {
  plan: {
    /** False until the transaction starting it is in a block. */
    confirmed: boolean;
    address: string;
    wait_blocks: number;
    wait_label: string;
    covered: string;
    staked: string;
    has_stakes: boolean;
    /** Spendable, outside the plan: "I'm still here" moves it in. */
    uncovered: string;
    has_uncovered: boolean;
    /** Maturing or unlocking, outside the plan: moved in once spendable. */
    uncovered_later: string;
    has_uncovered_later: boolean;
    /** Staked before the plan started: not covered until unstaked. */
    staked_outside: string;
    has_staked_outside: boolean;
    blocks_until_claimable: number | null;
    /** The heir could claim some of it now. */
    claimable_now: boolean;
    days_until_claimable: number | null;
    stake_days_until_claimable: number | null;
    refresh_due: boolean;
    claim_code: string;
  } | null;
  leftovers: string;
  has_leftovers: boolean;
  claims: {
    index: number;
    wait_label: string;
    waiting: string;
    claimable: string;
    can_claim: boolean;
    staked: string;
    has_stakes: boolean;
    /** The owner's stakes whose wait is over: each can be unstaked, staying in the plan. */
    stakes_ready: number;
    days_until_claimable: number | null;
  }[];
  claims_lost: boolean;
  wait_choices: { blocks: number; label: string }[];
  default_wait: number;
};
/** One of the wallet's transactions, decoded (Advanced, ADR 0033). */
export type RawTx = {
  txid: string;
  size: number;
  version: number;
  lock_time: number;
  coinbase: boolean;
  inputs: { spends: string; yours: boolean; amount: string | null }[];
  outputs: {
    index: number;
    amount: string;
    address: string;
    kind: "pay" | "stake" | "unbonding" | "data" | "extension";
    yours: boolean;
    reward_address: string | null;
    reward_yours: boolean;
  }[];
  hex: string;
};
/** Advanced mode's Node tab (ADR 0032). */
export type LogLine = { time: number; text: string };
export type PeerItem = {
  id: number;
  address: string;
  inbound: boolean;
  /** A light wallet or chat app that connected to us, not a node. */
  client: boolean;
  /** Null in light mode. */
  height_at_connect: number | null;
  /** The key the other side proved on our encrypted connection, as a fingerprint. Public. */
  key: string;
};
export type NodeInfo = {
  mode: Mode;
  network: string;
  chain_height: number;
  best_block_hash: string;
  best_block_time: number;
  wallet_height: number;
  /** Null in light mode, which fetches only the wallet's own. */
  waiting_transactions: number | null;
  peers: PeerItem[];
  /** This node's identity on encrypted connections, to read out (full mode only). */
  own_key: string | null;
  /** Chat home relays, each with the key its node proved when first seen (null until then). */
  relay_keys: { relay: string; key: string | null }[];
  /** Light mode: nodes set aside for an hour after sending bad data. */
  banned_nodes: string[];
  /** Light mode: nodes (as named in Settings) showing another key than the one pinned, with that key. */
  key_changed_nodes: { node: string; key: string }[];
  /** Light mode: blocks below the app's checkpoint whose cancellation was the nodes' word. */
  uncertain_blocks: number;
  /** Light mode: a node's waiting list was cut short. */
  queue_incomplete: boolean;
  last_sync: null | {
    time: number;
    height: number;
    blocks_checked: number;
    blocks_downloaded: number;
    blocks_undone: number;
  };
  /** Why the last sync failed, if it did. Shown on the tab, never logged. */
  last_sync_error: string | null;
  /** Light mode: what this app checked about stakes and votes itself. */
  stake_check: StakeCheck | null;
};
/** One coin for choosing coins by hand (Advanced, ADR 0030). */
export type CoinItem = {
  id: string;
  amount: string;
  address: string;
  confirmations: number;
  status: "spendable" | "maturing" | "unlocking";
  blocks_until_spendable: number;
};
export type ScheduledItem = {
  id: number;
  address: string;
  amount: string;
  /** Unix seconds when the 24-hour wait ends (the wallet must also be synced). */
  ready_at: number;
  ready: boolean;
};
export type HistoryItem = {
  txid: string;
  outgoing: boolean;
  /** Null only for a payment to yourself taken back out of its block, until it is in one again. */
  amount: string | null;
  /** A payment whose whole value went to this wallet's own addresses. */
  to_self: boolean;
  fee: string | null;
  time: number;
  confirmations: number;
  /** True for a mining or staking reward. */
  mined: boolean;
  /** True when the reward was payment for this wallet's stakes voting. */
  staking_reward: boolean;
  /** A block you mined: the stake votes the next block carried on it. Null or absent until then, before voting starts, and in light mode. */
  votes?: { approve: number; of: number } | null;
  /** Blocks until a mining reward can be spent; 0 otherwise. */
  blocks_until_spendable: number;
  /** "staked" or "unstaked" when the user moved their own coins. */
  staking: string | null;
  /** Light mode: in a block stakers may have cancelled, on the nodes' word. */
  possibly_cancelled: boolean;
  /** The owner of an inheritance you are heir to moved their own coins: nothing of yours moved. */
  inheritance?: boolean;
  /** In a block a final checkpoint covers: it can't be reversed. */
  final: boolean;
};

/** One transaction's Details view (ADR 0029): facts; the screen words them. */
export type TxDetails = {
  txid: string;
  kind: "sent" | "sent_to_self" | "received" | "mined" | "staking_reward" | "staked" | "unstaked";
  /**
   * What moved, without the fee. Null only for a payment to yourself that a
   * reorganisation or a rejected block took back out of its block.
   */
  amount: string | null;
  fee: string | null;
  /** Amount plus fee, for payments to someone else. */
  total: string | null;
  time: number;
  confirmations: number;
  block: number | null;
  blocks_until_spendable: number;
  /** Known only for payments made from this computer. */
  recipient: string | null;
  paid_to: string[];
  possibly_cancelled: boolean;
  /** In a block a final checkpoint covers: it can't be reversed. */
  final: boolean;
  /** Confirmed, not final yet: about how many blocks (a minute each) until it is. Null when final, unconfirmed, or finality isn't running yet. */
  blocks_until_final: number | null;
};

export type StakingInfo = {
  staked: string;
  unlocking: string;
  spendable: string;
  min_stake: string;
  stake_age_blocks: number;
  unlock_delay_blocks: number;
  stakes: {
    id: string;
    /** The name the user gave it (ADR 0095), local only. */
    name: string | null;
    amount: string;
    blocks_until_counting: number;
    /** Block that locked it, and the first block it counts from (ADR 0033). */
    locked_at: number;
    counts_from: number;
  }[];
  unlocking_coins: { amount: string; blocks_until_spendable: number }[];
  /** Stake burned because its finality key signed two conflicting votes; "0" when none. */
  burned: string;
  /** False until rewards exist. */
  rewards_live: boolean;
  /** Yearly yield for stakes that vote, percent, e.g. "35.00". "0.00" while voting is off. */
  apr_percent: string;
  /** Where apr_percent and network_voting_stake come from; both "" when unavailable. */
  figures: Figures;
  /** False in light mode: new stakes need the built-in node. */
  can_stake: boolean;
  /** Everything this wallet's stakes have been paid for voting. */
  rewards_earned: string;
  /** True while blocks need stake votes; null when not known (light mode). */
  voting_active: boolean | null;
  /** Stakes the network needs before voting switches on. */
  min_voting_stakes: number;
  /** First block whose voter period can have voters (ADR 0036). */
  voting_starts_at: number;
  /** Blocks until then; 0 once reached. */
  blocks_until_voting: number;
  /** Votes this wallet's stakes have cast since the app was opened. */
  votes_cast: number;
  /** Finality signing on this computer: "on", "watching", "confirming" (waiting for 4 network groups or 2 seed servers before a watch, ADR 0079, ADR 0120), "conflict" (waiting: a peer shows another branch, ADR 0120), "stopped" or "off". */
  finality_signing: "on" | "watching" | "confirming" | "conflict" | "stopped" | "off";
  /** While "watching": blocks until signing starts. */
  finality_blocks_until_on: number;
  /** While "confirming": network groups confirming the chain so far, of 4. */
  finality_confirming_groups: number | null;
  /** While "confirming": seed servers confirming it so far, of 2; null when this release pins no seeds (that path is closed). */
  finality_confirming_seeds: number | null;
  /** While "confirming": pinned seed servers connected at all (0: none can be reached); null as above. */
  finality_seeds_connected: number | null;
  /** While "watching": the long watch, the first time on this computer when only seed servers confirmed the chain (ADR 0120). */
  finality_long_watch: boolean;
  /** All stake counting for votes at the next block, network-wide. */
  network_voting_stake: string;
};

/** A registered helper node, as the chain records it (ADR 0075). */
export type HelperNodeItem = {
  key: string;
  name: string;
  founder_run: boolean;
  commission_percent: string;
  pending_commission_percent: string | null;
  pending_commission_from: number | null;
  status: "working" | "starting" | "degraded" | "not working" | "retiring";
  seats: number;
  carried: number;
  self_stake: string;
  claimed: string;
  cap: string;
  open: boolean;
};

export type StakeDelegationItem = {
  id: string;
  amount: string;
  /** The helper signing its votes now (key), or null: this wallet. */
  current: string | null;
  /** A helper's key, or "revoke", waiting for the next epoch. */
  pending: string | null;
  delegable: boolean;
};

export type HelperView = {
  available: boolean;
  reason: string | null;
  helpers: HelperNodeItem[];
  stakes: StakeDelegationItem[];
  next_boundary: number;
  blocks_until_boundary: number;
};

export type DelegationPreview = {
  action: "delegate" | "revoke";
  helper: string | null;
  commission_percent: string | null;
  stakes: number;
  amount: string;
  fee: string;
  blocks_until_effective: number;
};

/** Where this wallet's helper node runs (helper_run.rs). */
export type RunsOn = "this_computer" | "server";

/** This wallet's own helper node, for its dashboard. "verified" figures
 * come from the chain; the "reported" ones from this computer's own node. */
export type MyHelper = {
  key: string;
  runs_on: RunsOn;
  /** "staking", "ready to register", or the chain's status. */
  stage: string;
  registered: boolean;
  name: string;
  commission_percent: string | null;
  pending_commission_percent: string | null;
  pending_commission_from: number | null;
  self_stake: string;
  delegations: number;
  delegated: string;
  seats: number;
  carried: number;
  claimed: string;
  cap: string;
  commission_earned: string | null;
  running_here: boolean;
  uptime_secs: number | null;
  had_peer_percent: number | null;
  votes_signed: number | null;
  reachable: boolean | null;
  next_seq: number;
};

/** The "Run a helper node" screen (owner, 2026-12-09). */
export type HelperSetup = {
  available: boolean;
  reason: string | null;
  opens_at: number | null;
  opens_in_secs: number | null;
  min_self_stake: string;
  cap: string;
  active_helpers: number;
  spendable: string;
  reachability: Reachability;
  mine: MyHelper | null;
};

export type HelperRecordPreview = {
  action: "register" | "update" | "retire";
  name: string | null;
  commission_percent: string | null;
  fee: string;
  /** A commission change: the block it applies from. */
  commission_from: number | null;
};

export type StakingPreview = {
  action: "stake" | "unstake";
  amount: string;
  fee: string;
  wait_blocks: number;
};

export type MinerInfo = {
  /** Any lane is mining. */
  running: boolean;
  /** The CPU lane is mining (Advanced mode switches it apart from the GPU's). */
  cpu: boolean;
  threads: number;
  max_threads: number;
  tries_per_second: number;
  blocks_found: number;
  /** "battery" or "hot" while mining is holding back on purpose. */
  paused: string | null;
  temperature: number | null;
  problem: string | null;
  /** The lanes mining, in plain words ("CPU mining", "GPU mining"); empty when off. */
  lanes: string[];
  /** The CPU lane's algorithm ("RandomX"). */
  algorithm: string;
  /** RandomX is getting ready (seconds). */
  preparing: boolean;
  /** RandomX's fast mode in use; null until ready. */
  fast_mode: boolean | null;
  /** Fast mode was wanted but the computer hadn't the memory free. */
  low_memory: boolean;
  /** With low_memory: how much more to free for fast mode, in tenths of a GB (rounded up); null when it can't be worked out. */
  memory_to_free_tenths: number | null;
  /** What fast mode needs free, in tenths of a GB. */
  fast_mode_needs_tenths: number;
  /** RandomX threads this processor's L3 cache holds (2 MB each); null when its size isn't known. Shown, never applied. */
  suggested_threads: number | null;
  /** The CPU lane is held at the cap: RandomX has 40 of the last 100 blocks, so nothing is mined on it until the share drops. */
  capped: boolean;
  /** While a lane is capped and mining solo: which lanes the chain has room for now; null otherwise. */
  lane_room: { cpu: boolean; gpu: boolean } | null;
  /** GPUs that can mine (by name, in the order minerStartGpu numbers them). */
  gpus: string[];
  /** The GPU Simple mode's Start also mines on (its temperature can be read); null if none. */
  auto_gpu: number | null;
  /** The GPU lane, while it runs. */
  gpu: GpuLaneInfo | null;
  /** The CPU lane's shares while it mines for a pool; absent or null when
   * mining solo (Mine shows it under the lane's speed). */
  shares?: PoolShares | null;
  /** While mining waits for launch (ADR 0126): the launch time, Unix seconds. */
  waiting_for_launch?: number | null;
};

/** A lane's shares sent to its pool since mining started. */
export type PoolShares = {
  accepted: number;
  rejected: number;
};

export type GpuIntensity = "low" | "medium" | "high";

export type GpuLaneInfo = {
  /** Which of MinerInfo.gpus it mines on. */
  index: number;
  /** How much the card does per run; lower keeps the screen smoother. */
  intensity: GpuIntensity;
  device: string;
  tries_per_second: number;
  blocks_found: number;
  problem: string | null;
  /** The card's temperature in Celsius, where its driver reports one. */
  temperature: number | null;
  /** "battery" or "hot" while the graphics card holds back (a hot card pauses only itself). */
  paused: string | null;
  /** Its shares while it mines for a pool; absent or null when solo. */
  shares?: PoolShares | null;
  /** Building KawPow's dataset (DAG): on start and each new epoch; nothing is hashed meanwhile. */
  preparing: boolean;
  /** Held at the cap: KawPow has 40 of the last 100 blocks. */
  capped: boolean;
};

/** Bitcoin (ADR 0090): off unless turned on, test networks only. Amounts are BTC text. */
export type BtcSettings = { enabled: boolean; keep_in_tray: boolean };

/** Litecoin in this wallet (phase 8 L4): test networks only, off by default. */
export type LtcSettings = { enabled: boolean };

/** What the official pool holds in one coin (pool_mining.rs), formatted in that coin. */
export type HeldCoin = {
  /** "KSTD", "BTC" or "LTC". */
  coin: string;
  maturing: string;
  owed: string;
  inPayout: string;
  any: boolean;
  /** A parent coin: whether the pool has an address to pay it to. */
  addressSet: boolean;
};
export type PoolHoldings = { coins: HeldCoin[] };
/** The mining address's link to the official pool (pool_mining.rs). */
export type PoolLinkInfo = {
  linkedBtc: string | null;
  linkedLtc: string | null;
  linked: boolean;
  /** This wallet's addresses now, for coins turned on. */
  btc: string | null;
  ltc: string | null;
  /** Whether the pool still takes the link (null: it couldn't be asked). */
  confirmed: boolean | null;
};

/** SOL in this wallet (phase 8 S2): devnet only, off by default. */
export type SolSettings = { enabled: boolean };

export type SolSendPreview = {
  address: string;
  amount: string;
  fee: string;
  total: string;
  new_recipient: boolean;
  /** Large and to a new address: nothing was signed; it can only be scheduled. */
  needs_wait: boolean;
  high_fee: boolean;
  price_note: string | null;
  /** The address looks wrong (another chain's lookalike, or not a wallet's). */
  warning: string | null;
};

export type SolStatus = {
  available: boolean;
  enabled: boolean;
  running: boolean;
  /** SOL text: the balance less Solana's rent minimum. */
  spendable: string;
  /** Kept back as the rent minimum. */
  not_spendable_yet: string;
  /** "off", "starting", "ok", "disagree" or "problem". */
  sync: string;
  sync_words: string;
  price_usd: string | null;
  price_fresh: boolean;
  /** "devnet" or "localnet". */
  network: string;
};

/** XMR in this wallet (ADR 0059, ADR 0098): stagenet only, off by default.
 * `start`: where scanning starts, and for which wallet's address. */
export type XmrSettings = {
  enabled: boolean;
  start: { address: string; height: number; chosen: boolean } | null;
  /** The user's own monerod (Advanced mode, open decision #87): the only node asked when set. */
  own_node?: string | null;
  /** An own node chosen, waiting out its 24 hours, and when it takes
   * effect (Unix seconds; XMR review #3). */
  own_node_waiting?: string | null;
  own_node_from?: number | null;
};

export type XmrStatus = {
  available: boolean;
  enabled: boolean;
  running: boolean;
  /** XMR text: what can be sent now (less the network fee). */
  spendable: string;
  /** Received, still locked: 10 blocks (about 20 minutes), 60 for mining. */
  locked: string;
  /** This wallet's payments on their way, not yet 10 blocks deep. */
  waiting: number;
  /** "off", "needs_start", "starting", "scanning", "ok", "heavy" or "problem". */
  sync: string;
  sync_words: string;
  scanned_to: number | null;
  tip: number | null;
  scan_from: number | null;
  /** A block too heavy to scan stopped the scan; the user may let it through. */
  heavy_block: number | null;
  /** Choosing a payment's decoys failed before: trying again needs a go-ahead. */
  ring_retry: boolean;
  price_usd: string | null;
  price_fresh: boolean;
  /** "stagenet". */
  network: string;
};

/** The XMR export screen's contents (ADR 0059): keys only after the
 * password, every time; the 25 words and spend key in the full export only. */
export type XmrExportView = {
  network: string;
  address: string;
  /** null: the wallet doesn't know where it started (restore from the beginning). */
  restore_height: number | null;
  view_key: string;
  words: string | null;
  spend_key: string | null;
};

export type SavedXmrExport = { path: string; full: boolean };

/** How soon an XMR payment should be mined: the fee priority asked of the
 * Monero nodes (Advanced mode; Simple mode always sends "normal"). */
export type XmrPriority = "low" | "normal" | "elevated";

export type XmrSendPreview = {
  address: string;
  amount: string;
  /** The most the network fee can be (usually far less). */
  max_fee: string;
  total: string;
  new_recipient: boolean;
  needs_wait: boolean;
  price_note: string | null;
  warning: string | null;
  /** Faster's network rate is above the most the wallet pays, so it pays
   * that most and may be slower (XMR review #7). */
  fee_capped: boolean;
};

/** ETH and USDC in this wallet (ADR 0098): Sepolia only, off by default. */
export type EthSettings = { enabled: boolean };

/** ETH and USDC as two servers agree on them. Amounts are ETH and USDC text. */
export type EthStatus = {
  available: boolean;
  enabled: boolean;
  running: boolean;
  /** Finalized, less this wallet's own payments not final yet. */
  eth_spendable: string;
  /** Received, not final yet (about 13 minutes). */
  eth_confirming: string;
  usdc_spendable: string;
  usdc_confirming: string;
  /** USDC couldn't be read (ETH still was). */
  usdc_problem: string | null;
  /** This wallet's payments on their way. */
  waiting: number;
  /** Said while one has been on its way a long time. */
  waiting_words: string | null;
  /** "off", "starting", "ok", "disagree" or "problem". */
  sync: string;
  sync_words: string;
  /** This account has handed control to a contract (EIP-7702). */
  delegation_warning: string | null;
  price_usd: string | null;
  price_fresh: boolean;
  /** "sepolia". */
  network: string;
};

export type EthSendPreview = {
  /** "ETH" or "USDC". */
  asset: string;
  address: string;
  amount: string;
  /** The most the network fee can be, in ETH. */
  fee: string;
  /** For ETH, amount and fee together; empty for USDC. */
  total: string;
  new_recipient: boolean;
  needs_wait: boolean;
  high_fee: boolean;
  price_note: string | null;
  warning: string | null;
};

/** One of this wallet's ETH or USDC payments on its way. */
export type EthWaitingItem = {
  id: string;
  nonce: number;
  asset: string;
  amount: string;
  to: string;
  minutes: number;
  /** Replaced by a cancel; the payment may still be the one mined. */
  cancelled: boolean;
  max_fee: string;
};

export type EthReplacePreview = {
  id: string;
  /** "speed_up" or "cancel". */
  kind: string;
  asset: string;
  amount: string;
  to: string;
  new_fee: string;
  extra_fee: string;
};

export type BtcStatus = {
  /** Bitcoin can be turned on here (a test network). */
  available: boolean;
  enabled: boolean;
  /** The Bitcoin wallet is open (on, and this wallet unlocked). */
  running: boolean;
  /** What can be sent now. */
  spendable: string;
  /** Owned but not usable yet: the four below together. */
  not_spendable_yet: string;
  incoming: string;
  change: string;
  maturing: string;
  /** Received in a block, not yet `confirmations_needed` deep. */
  confirming: string;
  /** Why, and how long, beside `confirming`. */
  confirming_words: string;
  confirmations_needed: number;
  tip_height: number;
  sync: "off" | "starting" | "ok" | "peers_disagree" | "problem";
  sync_words: string;
  /**
   * While a restore checks the coin's history from an older checkpoint
   * (Litecoin only): how far it has got. Shown in place of `sync_words`
   * while `sync` is "starting".
   */
  restoring?: { block: number; of: number } | null;
  /** Dollars for one BTC ("67123.45"), if any price has loaded. */
  price_usd: string | null;
  /** The price is at most an hour old. */
  price_fresh: boolean;
  network: string;
};

export type BtcSendPreview = {
  address: string;
  amount: string;
  fee: string;
  total: string;
  new_recipient: boolean;
  /** Large and to a new address: nothing signed; it can only be scheduled. */
  needs_wait: boolean;
  fee_per_vbyte: number;
  /** The fee is more than a tenth of the amount. */
  high_fee: boolean;
  /** Set when the payment counted against the limit at an old or doubled price. */
  price_note: string | null;
  /** The network fee is a guess, and why (BTC review B-3). */
  fee_note: string | null;
  /** An address paid or saved before that looks like this one but isn't (BTC review B-4). */
  lookalike_of: string | null;
};

export type BtcScheduledItem = {
  id: number;
  address: string;
  amount: string;
  ready_at: number;
  ready: boolean;
  price_note: string | null;
};

export type BtcHistoryItem = {
  txid: string;
  sent: string;
  received: string;
  fee: string | null;
  /** 0 while unconfirmed. */
  confirmations: number;
  time: number | null;
  /** A payment of this wallet's that can still be sped up. */
  can_speed_up: boolean;
  /** In a block, not yet deep enough to spend: "Confirming". */
  confirming: boolean;
};

/** An XMR payment (xmr_history), derived in Rust from what the scan found.
 * No block time is known, only the block; `fee` only for payments made here. */
export type XmrHistoryItem = {
  txid: string;
  /** Spent this wallet's money; change it paid back is netted in. */
  outgoing: boolean;
  /** Incoming: received. Outgoing: paid to them when `fee` is known, else
   * what left the wallet with the fee included. */
  amount: string;
  fee: string | null;
  /** Not in a block and not recorded here: everything it spends, some of
   * which comes back as change. */
  at_most: boolean;
  height: number | null;
  confirmations: number;
  /** 10, or 60 for a mining reward. */
  needed: number;
  state: "pending" | "confirming" | "locked" | "done";
  miner: boolean;
  unlock_block: number | null;
  unlock_time: number | null;
  /** About when its block was made (Unix seconds), counted back from the
   * last scanned block's chain time: an estimate. null while not in a block. */
  about_time: number | null;
};

/** A SOL transaction (sol_history): Bitcoin's shape with SOL's 9 decimals,
 * finalized (confirmations 1). `fee` only when this wallet paid it. */
export type SolHistoryItem = BtcHistoryItem & {
  /** The network refused it: "Failed Solana payment", with the fee it cost. */
  failed: boolean;
  /** Not a plain transfer: "Other Solana activity", still with its amount. */
  other: boolean;
};

/** A KeyPay sale (keypay.rs): priced in Rust, paid to an address of its own. */
export type KeypaySale = {
  id: number;
  coin: "BTC" | "LTC";
  coin_name: string;
  address: string;
  /** The payment request the QR code holds. */
  uri: string;
  qr: boolean[][];
  /** What to send exactly, in the coin. */
  amount: string;
  /** The sale in dollars, "9.85". */
  usd: string;
  /** One coin's price it was priced at, "63317.00". */
  price_usd: string;
  /** Seconds left of the price hold. */
  hold_left: number;
  state: "waiting" | "seen" | "short" | "paid" | "expired" | "cancelled";
  state_words: string;
  received: string;
  /** Once paid: when it can be spent from this wallet. */
  spend_words: string;
};

/** Trade's test market (trade.rs): crates/market in process, test networks
 * only, made-up pools and test balances that are never the wallet's coins.
 * Every amount is an exact decimal string; every sum is done in Rust. */
export type MarketInfo = {
  /** "0.004": the whole fee per pool hop (ADR 0065). */
  fee_rate: string;
  pool_fee_rate: string;
  protocol_fee_rate: string;
  test_market: boolean;
};

export type MarketRow = {
  base: string;
  quote: string;
  trading: boolean;
  /** One base coin in the quote coin; null before it trades. */
  price: string | null;
  reserve_base: string;
  reserve_quote: string;
  depth_usd: string;
};

export type MarketBalance = { coin: string; balance: string; usd: string | null };

export type TradePreview = {
  id: number;
  route: string[];
  pay: string;
  pay_coin: string;
  receive: string;
  receive_coin: string;
  /** Below this, nothing is traded. */
  minimum: string;
  rate: string;
  fees: { pool: string; fee: string; coin: string }[];
  /** "0.42" (percent). */
  price_impact_pct: string;
  impact_warning: boolean;
  sentence: string;
};

export type TradeDone = { paid: string; paid_coin: string; received: string; received_coin: string };

export type OrderPreview = {
  id: number;
  kind: "limit-buy" | "limit-sell" | "stop-loss";
  market: string;
  holds: string;
  holds_coin: string;
  price: string;
  trigger: string | null;
  expires_days: number;
  sentence: string;
};

export type MarketOrder = {
  id: string;
  kind: "limit-buy" | "limit-sell" | "stop-loss";
  market: string;
  amount: string;
  trigger_price: string;
  expires: string;
};

export type MarketBook = {
  asks: { price: string; total: string }[];
  bids: { price: string; total: string }[];
};

export type OpeningWindow = {
  market: string;
  open_height: number;
  kstd: string;
  other: string;
  other_coin: string;
  price: string | null;
  depositors_kstd: number;
  depositors_other: number;
  depositors_needed: number;
};

/** The SOL history and how it was checked, worded as the balance is. */
export type SolHistory = {
  items: SolHistoryItem[];
  /** "off", "starting", "ok", "disagree" or "problem", as SolStatus. */
  sync: string;
  sync_words: string;
  /** Transactions are still being read, newer or further back. */
  incomplete: boolean;
  /** What isn't shown and why: payments Solana's servers no longer keep,
   * the oldest let go past the 1,000 kept. */
  notes: string[];
};

/** One ETH or USDC history row (eth_history). Amounts are text in the
 * row's own asset; the fee is always ETH. */
export type EthHistoryItem = {
  /** The transaction id, or "balance-<block>" for ETH worked out from the balance. */
  id: string;
  asset: "ETH" | "USDC";
  direction: "sent" | "received";
  amount: string;
  /** Who was paid, or who paid (checksummed); null when unknown. */
  counterparty: string | null;
  /** This wallet's own payments only. */
  fee: string | null;
  /** The fee is the most it could be (not yet known from the network). */
  fee_is_max: boolean;
  status: "waiting" | "confirming" | "final" | "failed" | "cancelled" | "dropped";
  status_words: string;
  block: number | null;
  time: number | null;
  /** `time` is an estimate (a USDC payment read from the servers carries
   * only its block): say "about". */
  time_estimated: boolean;
  /** Worked out from the balance: no sender is shown. */
  derived: boolean;
};

/** The ETH and USDC history and how it was checked, worded as the balance is. */
export type EthHistory = {
  items: EthHistoryItem[];
  /** "off", "starting", "ok", "disagree" or "problem", as EthStatus. */
  sync: string;
  sync_words: string;
  /** Still reading back, or a payment's fee not yet known. */
  incomplete: boolean;
  /** What isn't listed and why. */
  notes: string[];
};

/** This build's version (one number for the app, its updater and its
 * installer) and the network it runs on, for Settings' version line. */
export type AppVersion = {
  version: string;
  network: "mainnet" | "testnet" | "regtest";
};

/** An update a check found (strictly newer than this version). */
export type AvailableUpdate = {
  version: string;
  /** Plain-text release notes; null when none, or they held a link. */
  notes: string | null;
};

/** Settings → Updates (updates-and-vaults.md Part 1 §2). */
export type UpdateStatus = {
  current_version: string;
  /** The updater can run in this build (its release key is set). */
  configured: boolean;
  /** Why not, in plain words, when it can't. */
  off_reason: string | null;
  /** "Check for updates automatically" (on by default). */
  auto_check: boolean;
  checking: boolean;
  /** Unix seconds. */
  last_checked: number | null;
  /** Set only after the package was downloaded and its signature checked. */
  available: AvailableUpdate | null;
  /** Downloaded and its signature checked: Update now installs it. */
  downloaded: boolean;
  problem: string | null;
  /** To show before the user confirms Update now. */
  install_note: string;
};

/** A signed team announcement, already checked in Rust. Text only. */
export type Announcement = {
  id: number;
  /** info: Home banner, dismissable; important: banner on every screen;
   * critical: full-screen notice on every start. */
  level: "info" | "important" | "critical";
  /** Plain text: render as text, never as HTML or links. */
  text: string;
  issued: number;
  expires: number;
  dismissable: boolean;
  /** The only action offered: Update now (when updates can run). */
  can_update_now: boolean;
};

export const api = {
  /** Self-custody swaps (0.1.8): the user's swaps, and the swap board. */
  swaps: () => invoke<SwapItem[]>("swaps"),
  swapDetail: (counter: number) => invoke<SwapItem | null>("swap_detail", { counter }),
  swapHold: () => invoke<SwapHold | null>("swap_hold"),
  swapBoard: () => invoke<SwapBoardView>("swap_board"),
  /** Pays the posting fee after a native approval; locks nothing. */
  postSwapOffer: (draft: OfferDraft) => invoke<MyOffer>("post_swap_offer", { draft }),
  withdrawSwapOffer: () => invoke<void>("withdraw_swap_offer"),
  /** Starts the swap as taker after a native approval. */
  acceptSwapOffer: (id: string) => invoke<SwapItem>("accept_swap_offer", { id }),
  /** Starts the swap as maker (locks first) after a native approval. */
  confirmSwapAccept: (accept: string) => invoke<SwapItem>("confirm_swap_accept", { accept }),
  /** Settings' version line: this build's version and network. */
  appVersion: () => invoke<AppVersion>("app_version"),
  /** Settings → Updates. */
  updateStatus: () => invoke<UpdateStatus>("update_status"),
  /** Checks now (and downloads a newer version); never installs. */
  updateCheck: () => invoke<UpdateStatus>("update_check"),
  /** After the user confirmed (show `install_note` first): stops mining,
   * closes the wallet, installs the checked update and restarts. */
  updateInstall: () => invoke<void>("update_install"),
  setUpdateAutoCheck: (on: boolean) => invoke<UpdateStatus>("set_update_auto_check", { on }),
  /** Verified announcements to show now. */
  announcements: () => invoke<Announcement[]>("announcements"),
  /** Info announcements only. */
  dismissAnnouncement: (id: number) => invoke<void>("dismiss_announcement", { id }),
  /** The important banner's words when most of the network signals rules
   * this version doesn't know (ADR 0053); null otherwise. */
  networkVersionWarning: () => invoke<string | null>("network_version_warning"),
  btcSettings: () => invoke<BtcSettings>("btc_settings"),
  /** Turning Bitcoin off needs the password (ADR 0093). */
  setBtcSettings: (settings: BtcSettings, password: string | null = null) =>
    invoke<BtcSettings>("set_btc_settings", { settings, password }),
  btcStatus: () => invoke<BtcStatus>("btc_status"),
  btcReceive: () => invoke<ReceiveInfo>("btc_receive"),
  btcGettingReady: () => invoke<GettingReady | null>("btc_getting_ready"),
  prepareBtcSend: (address: string, amount: string, feePerVbyte: number | null) =>
    invoke<BtcSendPreview>("prepare_btc_send", { address, amount, feePerVbyte }),
  /** The app asks for approval in a window of its own; the txid back. */
  confirmBtcSend: () => invoke<string>("confirm_btc_send"),
  cancelBtcSend: () => invoke<void>("cancel_btc_send"),
  scheduleBtcSend: (address: string, amount: string) =>
    invoke<BtcScheduledItem>("schedule_btc_send", { address, amount }),
  btcScheduled: () => invoke<BtcScheduledItem[]>("btc_scheduled"),
  cancelBtcScheduled: (id: number) => invoke<void>("cancel_btc_scheduled", { id }),
  prepareScheduledBtcSend: (id: number) =>
    invoke<BtcSendPreview>("prepare_scheduled_btc_send", { id }),
  /** The app asks for approval of the new fee in a window of its own. */
  speedUpBtcSend: (txid: string) => invoke<string>("speed_up_btc_send", { txid }),
  btcHistory: (limit: number) => invoke<BtcHistoryItem[]>("btc_history", { limit }),
  /** Dollars that can still be sent today ("950.00"); null without a limit. */
  btcLeftToday: () => invoke<string | null>("btc_left_today"),
  // Litecoin: Bitcoin's types, its own wallet (phase 8 L4).
  ltcSettings: () => invoke<LtcSettings>("ltc_settings"),
  setLtcSettings: (settings: LtcSettings, password: string | null = null) =>
    invoke<LtcSettings>("set_ltc_settings", { settings, password }),
  ltcStatus: () => invoke<BtcStatus>("ltc_status"),
  ltcReceive: () => invoke<ReceiveInfo>("ltc_receive"),
  prepareLtcSend: (address: string, amount: string, feePerVbyte: number | null) =>
    invoke<BtcSendPreview>("prepare_ltc_send", { address, amount, feePerVbyte }),
  confirmLtcSend: () => invoke<string>("confirm_ltc_send"),
  speedUpLtcSend: (txid: string) => invoke<string>("speed_up_ltc_send", { txid }),
  cancelLtcSend: () => invoke<void>("cancel_ltc_send"),
  scheduleLtcSend: (address: string, amount: string) =>
    invoke<BtcScheduledItem>("schedule_ltc_send", { address, amount }),
  ltcScheduled: () => invoke<BtcScheduledItem[]>("ltc_scheduled"),
  prepareScheduledLtcSend: (id: number) =>
    invoke<BtcSendPreview>("prepare_scheduled_ltc_send", { id }),
  ltcHistory: (limit: number) => invoke<BtcHistoryItem[]>("ltc_history", { limit }),
  // SOL (phase 8 S2): its balance as servers agree on it, and receiving.
  solSettings: () => invoke<SolSettings>("sol_settings"),
  setSolSettings: (settings: SolSettings) => invoke<SolSettings>("set_sol_settings", { settings }),
  solStatus: () => invoke<SolStatus>("sol_status"),
  solHistory: (limit: number) => invoke<SolHistory>("sol_history", { limit }),
  solReceive: () => invoke<ReceiveInfo>("sol_receive"),
  prepareSolSend: (address: string, amount: string) =>
    invoke<SolSendPreview>("prepare_sol_send", { address, amount }),
  /** The app asks for approval in a window of its own; the payment's id back. */
  confirmSolSend: () => invoke<string>("confirm_sol_send"),
  cancelSolSend: () => invoke<void>("cancel_sol_send"),
  scheduleSolSend: (address: string, amount: string) =>
    invoke<BtcScheduledItem>("schedule_sol_send", { address, amount }),
  solScheduled: () => invoke<BtcScheduledItem[]>("sol_scheduled"),
  prepareScheduledSolSend: (id: number) =>
    invoke<SolSendPreview>("prepare_scheduled_sol_send", { id }),
  // ETH and USDC (ADR 0098): balances as servers agree on them, receiving,
  // sending, and speeding up or cancelling a payment on its way.
  ethSettings: () => invoke<EthSettings>("eth_settings"),
  setEthSettings: (settings: EthSettings) => invoke<EthSettings>("set_eth_settings", { settings }),
  ethStatus: () => invoke<EthStatus>("eth_status"),
  ethReceive: () => invoke<ReceiveInfo>("eth_receive"),
  prepareEthSend: (asset: string, address: string, amount: string, speed: string) =>
    invoke<EthSendPreview>("prepare_eth_send", { asset, address, amount, speed }),
  confirmEthSend: () => invoke<string>("confirm_eth_send"),
  cancelEthSend: () => invoke<void>("cancel_eth_send"),
  scheduleEthSend: (asset: string, address: string, amount: string) =>
    invoke<BtcScheduledItem>("schedule_eth_send", { asset, address, amount }),
  ethScheduled: () => invoke<BtcScheduledItem[]>("eth_scheduled"),
  prepareScheduledEthSend: (id: number) =>
    invoke<EthSendPreview>("prepare_scheduled_eth_send", { id }),
  ethWaiting: () => invoke<EthWaitingItem[]>("eth_waiting"),
  /** Kept history, newest first; asks no server. */
  ethHistory: (limit: number) => invoke<EthHistory>("eth_history", { limit }),
  prepareEthReplace: (id: string, kind: string, confirmHighFee: boolean) =>
    invoke<EthReplacePreview>("prepare_eth_replace", { id, kind, confirmHighFee }),
  confirmEthReplace: () => invoke<string>("confirm_eth_replace"),
  cancelEthReplace: () => invoke<void>("cancel_eth_replace"),
  xmrSettings: () => invoke<XmrSettings>("xmr_settings"),
  setXmrEnabled: (enabled: boolean) => invoke<XmrSettings>("set_xmr_enabled", { enabled }),
  /** Checked in Rust (http/https only, no user name or password); null for the public nodes. */
  setXmrOwnNode: (url: string | null, password?: string) =>
    invoke<XmrSettings>("set_xmr_own_node", { url, password: password ?? null }),
  setXmrScanFrom: (height: number) => invoke<XmrSettings>("set_xmr_scan_from", { height }),
  /** Unix seconds of "about when you made this wallet"; 0 scans everything. */
  setXmrScanFromDate: (time: number) => invoke<XmrSettings>("set_xmr_scan_from_date", { time }),
  xmrStatus: () => invoke<XmrStatus>("xmr_status"),
  /** Newest first; from this device's own scan, nothing asked of a node. */
  xmrHistory: (limit: number) => invoke<XmrHistoryItem[]>("xmr_history", { limit }),
  /** A fresh subaddress each time (ADR 0059 #4). */
  xmrReceive: () => invoke<ReceiveInfo>("xmr_receive"),
  /** The primary address, for Advanced mode only. */
  xmrPrimaryAddress: () => invoke<string>("xmr_primary_address"),
  xmrAllowHeavyBlock: () => invoke<void>("xmr_allow_heavy_block"),
  xmrExport: (password: string, full: boolean) =>
    invoke<XmrExportView>("xmr_export", { password, full }),
  /** Rust opens the save dialog; null when it was closed. */
  saveXmrExport: (password: string, full: boolean, filePassword: string, allowCloud: boolean) =>
    invoke<SavedXmrExport | null>("save_xmr_export", { password, full, filePassword, allowCloud }),
  /** Blocks screenshots while a secret is shown; false where it can't. */
  setScreenProtected: (on: boolean) => invoke<boolean>("set_screen_protected", { on }),
  xmrAllowRingRetry: () => invoke<number>("xmr_allow_ring_retry"),
  prepareXmrSend: (address: string, amount: string, priority: XmrPriority = "normal") =>
    invoke<XmrSendPreview>("prepare_xmr_send", { address, amount, priority }),
  confirmXmrSend: () => invoke<string>("confirm_xmr_send"),
  cancelXmrSend: () => invoke<void>("cancel_xmr_send"),
  scheduleXmrSend: (address: string, amount: string) =>
    invoke<BtcScheduledItem>("schedule_xmr_send", { address, amount }),
  xmrScheduled: () => invoke<BtcScheduledItem[]>("xmr_scheduled"),
  prepareScheduledXmrSend: (id: number) =>
    invoke<XmrSendPreview>("prepare_scheduled_xmr_send", { id }),
  stakingInfo: () => invoke<StakingInfo>("staking_info"),
  setFinalitySigning: (on: boolean) => invoke<void>("set_finality_signing", { on }),
  /** False when the user closed the save dialog. */
  exportSigningHistory: () => invoke<boolean>("export_signing_history"),
  /** Null when the user closed the dialog. */
  importSigningHistory: () =>
    invoke<{ votes: number; highest_epoch: number } | null>("import_signing_history"),
  prepareStake: (amount: string) => invoke<StakingPreview>("prepare_stake", { amount }),
  prepareUnstake: (id: string) => invoke<StakingPreview>("prepare_unstake", { id }),
  confirmStaking: () => invoke<string>("confirm_staking"),
  cancelStaking: () => invoke<void>("cancel_staking"),
  /** Registered helper nodes and who signs each stake's votes (ADR 0075). */
  helperNodes: () => invoke<HelperView>("helper_nodes"),
  helperSetup: () => invoke<HelperSetup>("helper_setup"),
  /** Null: the key-file dialog was closed (on a server). */
  prepareHelperStake: (amount: string, runsOn: RunsOn, password?: string) =>
    invoke<StakingPreview | null>("prepare_helper_stake", { amount, runsOn, password: password ?? null }),
  prepareHelperRecord: (
    action: "register" | "update" | "retire",
    fields: { name?: string; commission?: string; payout?: string; password?: string },
  ) =>
    invoke<HelperRecordPreview>("prepare_helper_record", {
      action,
      name: fields.name ?? null,
      commission: fields.commission ?? null,
      payout: fields.payout ?? null,
      password: fields.password ?? null,
    }),
  confirmHelperRecord: () => invoke<string>("confirm_helper_record"),
  helperServerSteps: () => invoke<string | null>("helper_server_steps"),
  helperPayoutAddress: () => invoke<string | null>("helper_payout_address"),
  /** Hands stakes' votes to `helper` (its key), or with null takes them back. */
  prepareDelegation: (stakes: string[], helper: string | null) =>
    invoke<DelegationPreview>("prepare_delegation", { stakes, helper }),
  confirmDelegation: () => invoke<string>("confirm_delegation"),
  cancelDelegation: () => invoke<void>("cancel_delegation"),
  /** Starts mining; with withGpu (Simple mode) the graphics card whose temperature can be read mines too.
   * With `pool`, each lane mines for that pool ("stratum+tcp://host:port", or the official pool's "stratum+ssl://host:port", pinned to its key; test networks only), else solo. */
  minerStart: (threads: number | null, withGpu: boolean, pool: { cpu: string; gpu: string } | null = null) =>
    invoke<MinerInfo>("miner_start", { threads, withGpu, cpuPool: pool?.cpu ?? null, gpuPool: pool?.gpu ?? null }),
  minerStop: () => invoke<void>("miner_stop"),
  /** Switches the GPU lane on (Advanced mode's own switch). */
  minerStartGpu: (index: number, intensity: GpuIntensity | null = null, pool: string | null = null) =>
    invoke<MinerInfo>("miner_start_gpu", { index, intensity, pool }),
  /** The pools Mine lists: on test networks the official pool, from its own stats ("–" where a figure can't be had); none on mainnet. */
  miningPools: () => invoke<MiningPool[]>("mining_pools"),
  /** The address mining machines (ASICs) put in their pool settings. */
  miningAddress: () => invoke<string>("mining_address"),
  /** Whether the mining address is linked to the official pool, and to which Bitcoin and Litecoin addresses. */
  poolLink: () => invoke<PoolLinkInfo>("pool_link"),
  /** Links this wallet's Bitcoin and Litecoin addresses to the official pool: signed only once the user approves the text in a native dialog. */
  linkPoolAddresses: () => invoke<PoolLinkInfo>("link_pool_addresses"),
  /** What the official pool holds for this wallet, as the pool says; null when it can't be read. */
  poolHoldings: () => invoke<PoolHoldings | null>("pool_holdings"),
  /** Advanced mode: the processor stops; a graphics card mining carries on. */
  minerStopCpu: () => invoke<void>("miner_stop_cpu"),
  /** The current password first; the recovery words stay the same. */
  changePassword: (current: string, next: string) =>
    invoke<void>("change_password", { current, new: next }),
  minerStopGpu: () => invoke<void>("miner_stop_gpu"),
  minerStatus: () => invoke<MinerInfo>("miner_status"),
  /** The mining settings as a kstd-miner config file (no secrets). */
  minerConfig: (threads: number | null) => invoke<string>("miner_config", { threads }),
  status: () => invoke<Status>("status"),
  createWallet: (password: string) => invoke<void>("create_wallet", { password }),
  restoreWallet: (phrase: string, password: string) =>
    invoke<void>("restore_wallet", { phrase, password }),
  checkRecoveryWords: (phrase: string) => invoke<number>("check_recovery_words", { phrase }),
  recoveryWordList: () => invoke<string[]>("recovery_word_list"),
  setPreferences: (preferences: Preferences) =>
    invoke<void>("set_preferences", { preferences }),
  safetyInfo: () => invoke<SafetyInfo>("safety_info"),
  changeSafety: (dailyLimit: string | null, largeSend: string | null, password: string | null) =>
    invoke<number | null>("change_safety", { dailyLimit, largeSend, password }),
  cancelSafetyChange: () => invoke<void>("cancel_safety_change"),
  changeUsdSafety: (dailyLimit: string | null, largeSend: string | null, password: string | null) =>
    invoke<number | null>("change_usd_safety", { dailyLimit, largeSend, password }),
  cancelUsdSafetyChange: () => invoke<void>("cancel_usd_safety_change"),
  setPriceFeed: (on: boolean, password: string | null) =>
    invoke<number | null>("set_price_feed", { on, password }),
  startCheckup: (password: string) => invoke<number[]>("start_checkup", { password }),
  finishCheckup: (answers: string[]) => invoke<boolean>("finish_checkup", { answers }),
  cancelCheckup: () => invoke<void>("cancel_checkup"),
  signMessage: (address: string, message: string) =>
    invoke<string>("sign_message", { address, message }),
  verifyMessage: (address: string, message: string, signature: string) =>
    invoke<boolean>("verify_message", { address, message, signature }),
  notices: () => invoke<Notice[]>("notices"),
  markNoticesRead: () => invoke<void>("mark_notices_read"),
  /** Address field holds the link; the QR code encodes it. */
  keypayTotal: (lines: string[]) => invoke<string>("keypay_total", { lines }),
  keypayCharge: (total: string, coin: "BTC" | "LTC") =>
    invoke<KeypaySale>("keypay_charge", { total, coin }),
  keypaySale: (id: number) => invoke<KeypaySale>("keypay_sale", { id }),
  keypayCancel: (id: number) => invoke<KeypaySale>("keypay_cancel", { id }),
  /** Trade's test market (test networks only; see MarketInfo). */
  marketInfo: () => invoke<MarketInfo>("market_info"),
  markets: () => invoke<MarketRow[]>("markets"),
  marketBalances: () => invoke<MarketBalance[]>("market_balances"),
  previewTrade: (from: string, to: string, amount: string, maxSlippageBps: number) =>
    invoke<TradePreview>("preview_trade", { from, to, amount, maxSlippageBps }),
  /** Opens the native approval dialog; the words come from Rust. */
  confirmTrade: (id: number) => invoke<TradeDone>("confirm_trade", { id }),
  previewOrder: (o: {
    market: string;
    side: "buy" | "sell";
    kind: "limit" | "stop";
    amount: string;
    price: string;
    trigger: string | null;
    expiresDays: number;
  }) => invoke<OrderPreview>("preview_order", o),
  confirmOrder: (id: number) => invoke<string>("confirm_order", { id }),
  cancelOrder: (id: string) => invoke<string>("cancel_order", { id }),
  myOrders: () => invoke<MarketOrder[]>("my_orders"),
  marketBook: (market: string) => invoke<MarketBook>("market_book", { market }),
  marketOpening: () => invoke<OpeningWindow[]>("market_opening"),
  paymentLink: (amount: string | null, message: string | null) =>
    invoke<ReceiveInfo>("payment_link", { amount, message }),
  readPaymentLink: (link: string) => invoke<LinkRequest>("read_payment_link", { link }),
  /** Reads a QR code in Rust; the pixels go as raw bytes, not JSON. Null: no code yet. */
  scanQr: (frame: Frame) =>
    invoke<LinkRequest | null>("scan_qr", frame.pixels, {
      headers: { "x-width": String(frame.width), "x-height": String(frame.height) },
    }),
  familyInfo: () => invoke<FamilyInfo | null>("family_info"),
  inheritanceInfo: () => invoke<InheritanceInfo>("inheritance_info"),
  heirCode: () => invoke<string>("heir_code"),
  /** Looks for the inheritance's coins on the chain; can take minutes. */
  addClaim: (code: string) => invoke<void>("add_claim", { code }),
  /** Moves are confirmed with confirmMove (naming the move shown) or dropped with cancelSend. */
  preparePlan: (heirCode: string, waitBlocks: number) =>
    invoke<SendPreview>("prepare_plan", { heirCode, waitBlocks }),
  preparePlanRefresh: () => invoke<SendPreview>("prepare_plan_refresh"),
  prepareEndPlan: () => invoke<SendPreview>("prepare_end_plan"),
  prepareMoveLeftovers: () => invoke<SendPreview>("prepare_move_leftovers"),
  prepareClaim: (index: number) => invoke<SendPreview>("prepare_claim", { index }),
  /** Confirmed with confirmMove("unstake") or dropped with cancelStaking. */
  prepareClaimUnstake: (index: number) =>
    invoke<StakingPreview>("prepare_claim_unstake", { index }),
  /** Rust asks for the folder and writes the letter; only its path comes back. */
  writeInheritanceLetter: (heirName: string) =>
    invoke<string>("write_inheritance_letter", { heirName }),
  /** Rust asks for the folder and writes the pages; only file paths come back. */
  makeFamilyPieces: (password: string, threshold: number, count: number, names: string[]) =>
    invoke<string[]>("make_family_pieces", { password, threshold, count, names }),
  markPieceGiven: (index: number, given: boolean) =>
    invoke<void>("mark_piece_given", { index, given }),
  deleteFamilyFiles: () => invoke<number>("delete_family_files"),
  practiceFamily: (pieces: string[]) => invoke<boolean>("practice_family", { pieces }),
  recoverFromFamily: (pieces: string[]) => invoke<string[]>("recover_from_family", { pieces }),
  pieceWordList: () => invoke<string[]>("piece_word_list"),
  unlock: (password: string) => invoke<void>("unlock", { password }),
  lock: () => invoke<void>("lock_wallet"),
  backupWords: () => invoke<string[]>("backup_words"),
  backupQuiz: () => invoke<number[]>("backup_quiz"),
  confirmBackup: (answers: string[]) => invoke<boolean>("confirm_backup", { answers }),
  overview: () => invoke<Overview>("overview"),
  /** The offline banner's Try again: dials now. False if a try started in the last 10 seconds. */
  tryAgain: () => invoke<boolean>("try_again"),
  // ADR 0095: names and labels, local only.
  addressBook: () => invoke<ContactItem[]>("address_book"),
  saveContact: (address: string, name: string) =>
    invoke<ContactItem>("save_contact", { address, name }),
  removeContact: (address: string) => invoke<void>("remove_contact", { address }),
  ownAddresses: () => invoke<OwnAddressItem[]>("own_addresses"),
  newAddress: (label: string) => invoke<ReceiveInfo>("new_address", { label }),
  ownAddressInfo: (address: string) => invoke<ReceiveInfo>("own_address_info", { address }),
  setAddressLabel: (address: string, label: string) =>
    invoke<void>("set_address_label", { address, label }),
  setStakeName: (id: string, name: string) => invoke<void>("set_stake_name", { id, name }),
  receive: () => invoke<ReceiveInfo>("receive"),
  checkAddress: (address: string) => invoke<AddressCheck>("check_address", { address }),
  prepareSend: (
    address: string,
    amount: string,
    feePerByte: number | null = null,
    coins: string[] = [],
  ) => invoke<SendPreview>("prepare_send", { address, amount, feePerByte, coins }),
  coins: () => invoke<CoinItem[]>("coins"),
  nodeInfo: () => invoke<NodeInfo>("node_info"),
  /** Every coin's payments as CSV, built here and saved where the user picks; null if they closed the dialog. */
  exportHistoryCsv: () => invoke<HistoryExport | null>("export_history_csv"),
  /** The Explorer: read-only, from this computer's node or light mode's checked headers. */
  explorerSummary: () => invoke<ExplorerSummary>("explorer_summary"),
  networkStats: () => invoke<NetworkStats | null>("network_stats"),
  reachability: () => invoke<Reachability>("reachability"),
  allowThroughFirewall: () => invoke<boolean>("allow_through_firewall"),
  explorerBlocks: (before: number | null, limit: number) =>
    invoke<ExplorerBlocks>("explorer_blocks", { before, limit }),
  explorerLookup: (query: string) => invoke<ExplorerLookup>("explorer_lookup", { query }),
  /** Light mode: follow the waiting deep reorganisation (Advanced mode only, after a typed confirm). */
  approveLightFork: (fork: string, tip: string) =>
    invoke<void>("approve_light_fork", { fork, tip }),
  trustNodeKey: (node: string, key: string) => invoke<void>("trust_node_key", { node, key }),
  logs: () => invoke<LogLine[]>("logs"),
  rpcConsole: (line: string) => invoke<string>("rpc_console", { line }),
  rawTransaction: (txid: string) => invoke<RawTx | null>("raw_transaction", { txid }),
  /** False when the user closed the save dialog. */
  saveRawTransaction: (txid: string) => invoke<boolean>("save_raw_transaction", { txid }),
  /** Combining small coins into one; confirmed with confirmSend. */
  prepareCombine: () => invoke<SendPreview>("prepare_combine"),
  confirmSend: () => invoke<string>("confirm_send"),
  confirmMove: (kind: "start" | "refresh" | "end" | "leftovers" | "claim" | "unstake") =>
    invoke<string>("confirm_move", { kind }),
  cancelSend: () => invoke<void>("cancel_send"),
  scheduleSend: (address: string, amount: string) =>
    invoke<ScheduledItem>("schedule_send", { address, amount }),
  scheduled: () => invoke<ScheduledItem[]>("scheduled"),
  cancelScheduled: (id: number) => invoke<void>("cancel_scheduled", { id }),
  prepareScheduled: (id: number) => invoke<SendPreview>("prepare_scheduled", { id }),
  history: (limit: number) => invoke<HistoryItem[]>("history", { limit }),
  transactionDetails: (txid: string) =>
    invoke<TxDetails | null>("transaction_details", { txid }),
  devMine: (count: number) => invoke<number>("dev_mine", { count }),
  /** Saved connection settings (they apply after a restart). */
  connectionSettings: () => invoke<ConnectionSettings>("connection_settings"),
  /** The network's built-in seed nodes, run by the Keystead project. */
  seedNodes: () => invoke<string[]>("seed_nodes"),
  setConnectionSettings: (settings: ConnectionSettings) =>
    invoke<ConnectionSettings>("set_connection_settings", { settings }),
  /** Locks the wallet and restarts the app, so saved settings apply. */
  restartApp: () => invoke<void>("restart_app"),
  chatStatus: () => invoke<ChatStatus>("chat_status"),
  chatSetName: (name: string) => invoke<void>("chat_set_name", { name }),
  chatSetRelays: (relays: string[]) => invoke<void>("chat_set_relays", { relays }),
  chatContacts: () => invoke<ChatContact[]>("chat_contacts"),
  chatMessages: (contact: number, limit: number) =>
    invoke<ChatMessage[]>("chat_messages", { contact, limit }),
  chatMarkRead: (contact: number) => invoke<void>("chat_mark_read", { contact }),
  chatSendText: (contact: number, text: string) =>
    invoke<void>("chat_send_text", { contact, text }),
  /** After paying their request: Rust checks the payment matches it before telling them. */
  chatTellPaid: (contact: number, message: string, txid: string) =>
    invoke<void>("chat_tell_paid", { contact, message, txid }),
  /** Paid to this wallet's own address, which Rust fills in. */
  chatRequestPayment: (contact: number, amount: string, note: string) =>
    invoke<void>("chat_request_payment", { contact, amount, note }),
  chatNewInvite: () => invoke<ChatInvite>("chat_new_invite"),
  chatAcceptInvite: (link: string) => invoke<ChatAccepted>("chat_accept_invite", { link }),
  chatCancelPending: (contact: number) => invoke<number>("chat_cancel_pending", { contact }),
  chatRestore: (relays: string[]) => invoke<ChatRestored>("chat_restore", { relays }),
  /** On the relays named, if any (else the nodes named); checks them for older backups first. */
  chatKeepThisChat: () => invoke<void>("chat_keep_this_chat"),
  chatStartFresh: (relays: string[]) => invoke<void>("chat_start_fresh", { relays }),
  chatGroups: () => invoke<ChatGroup[]>("chat_groups"),
  chatGroupMessages: (group: number, limit: number) =>
    invoke<ChatGroupMessage[]>("chat_group_messages", { group, limit }),
  chatGroupMarkRead: (group: number) => invoke<void>("chat_group_mark_read", { group }),
  /** Starts a group you run, inviting contacts. Returns its ID. */
  chatCreateGroup: (name: string, contacts: number[]) =>
    invoke<number>("chat_create_group", { name, contacts }),
  chatGroupAdd: (group: number, contacts: number[]) =>
    invoke<void>("chat_group_add", { group, contacts }),
  chatGroupRemove: (group: number, member: string) =>
    invoke<void>("chat_group_remove", { group, member }),
  /** You checked who's in a group that came back from your backup. */
  chatGroupConfirm: (group: number) => invoke<void>("chat_group_confirm", { group }),
  chatGroupJoin: (group: number) => invoke<void>("chat_group_join", { group }),
  /** Leaves a group, or says no to an invite to one. */
  chatGroupLeave: (group: number) => invoke<void>("chat_group_leave", { group }),
  chatGroupSendText: (group: number, text: string) =>
    invoke<void>("chat_group_send_text", { group, text }),
  /** The official channels; reads the relays when due. */
  channels: () => invoke<Channel[]>("channels"),
  /** A channel's checked posts, oldest first; marks them looked at. */
  channelMessages: (id: string) => invoke<ChannelMessage[]>("channel_messages", { id }),
  /** Open rooms only: Rust refuses the team channel, and signs in Rust. */
  channelPost: (id: string, text: string) => invoke<void>("channel_post", { id, text }),
  /** Suggestions and Requests only; once per wallet. */
  channelVote: (id: string, post: string) => invoke<void>("channel_vote", { id, post }),
  /** Reads a chat invite's QR code; sent as for scanQr. Null: no code yet. */
  scanChatInvite: (frame: Frame) =>
    invoke<string | null>("scan_chat_invite", frame.pixels, {
      headers: { "x-width": String(frame.width), "x-height": String(frame.height) },
    }),
};

export type Api = typeof api;

/** Rust errors arrive as plain strings already written for people. */
export function errorText(e: unknown): string {
  return typeof e === "string" ? e : e instanceof Error ? e.message : messages().common.somethingWentWrong;
}
