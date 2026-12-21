// Strings for screens/Node.tsx, Updates.tsx, Details.tsx, Connection.tsx, AddressBook.tsx, SendChoices.tsx, SignMessage.tsx, ScanQr.tsx, RawTransaction.tsx, Notices.tsx.
import { plural } from "../plural";

export const tools = {
  node: {
    copyLogFailed: "Could not copy. Select the log and copy it by hand.",
    keyTrusted: "{address}: its new key is trusted; it is used again from the next sync.",
    keyChanged:
      "{address} shows a different key than before, so it isn't used. Someone may be in between you and it. If its operator tells you its key changed, compare it with the one they read out, then trust it.",
    keyShowsNow: "The key it shows now:",
    keyShowsNowLabel: (address: string) => `Key ${address} shows now`,
    trustNewKey: "Trust its new key",
    /** What the user types to approve a deep reorganisation. */
    approveWords: "follow the other branch",
    approved: (height: number) =>
      `Approved. The wallet follows the other branch at the next sync, if it still reaches block ${height}.`,
    approveOtherBranch: "Approve the other branch",
    splitAlert: (forkHeight: number, tipHeight: number, reason: string) =>
      `The network split at block ${forkHeight}. Another branch, now reaching block ${tipHeight}, has more mining work behind it, but ${reason}. That is more than this app follows without asking.`,
    reasonTooDeep: (blocks: number) =>
      `following it would undo the last ${blocks} blocks this wallet follows`,
    reasonTooFar: (blocks: number) =>
      `it runs ${blocks} blocks past the split, too far for this app to check the stakes created on it`,
    attackerWarning:
      "An attacker who controls your nodes could show you a branch like this. Approve it only if you know the network really moved to it, for example from the Keystead project's announcements or from your own full node. If you aren't sure, don't approve: update the app, or switch to full-node mode.",
    splitAt: (hash: string) => `Split at: ${hash}`,
    otherBranchAt: (hash: string) => `Other branch now at: ${hash}`,
    approveHint:
      "The split block stays the same; the other branch's newest block changes as it grows. Approving covers that branch up to the block shown.",
    typeToApprove: "To approve, type {words}",
    approve: "Approve",
    typeTheWords: "Type the words to approve.",
    checkedHere: "Checked here",
    whatThisAppChecks: "What this app checks",
    checksVerified: "Mining work and the stakers' votes, on every block the wallet follows",
    checksWorkOnly: (from: number | null) =>
      `Mining work and the stakers' votes, but since block ${from} the blocks count as backed by mining only: the app was closed a long time, so those stakers may have sold their keys since, and too few nodes on different networks agreed. An app update covers those blocks.`,
    checkingStartedAt: "Checking started at",
    firstBlock: "The first block",
    startedFrom: (block: number | null) =>
      `Block ${block}, the checkpoint this version of the app ships with`,
    otherBranches: "Other branches",
    noHeavierBranch: "None with more mining work",
    heavierPending: (height: number | null) =>
      `A heavier branch is waiting for checks (up to block ${height}). The wallet stays on the branch it checked meanwhile.`,
    needsApproval: "A deep split is waiting for your approval (below).",
    updateNeeded: "Update needed",
    upgradeFrom: (block: number) =>
      `From block ${block}, the stakers' record doesn't match what this version works out, with every proof present. The network may use a rule this version doesn't know. The wallet stays at the last block it could check.`,
    appVersion: "App version",
    checkpointOutdated:
      "Its checkpoint is over 90 days old. Update the app to keep your balance checked.",
    heading: "Node",
    network: "Network",
    mode: "Mode",
    modeLight:
      "Light: headers, block filters and the stakers' votes from your nodes, checked here",
    modeFull: "Full node: every block downloaded and checked on this computer",
    ownKey: "This node's key",
    bestBlock: "Best block",
    bestBlockAt: (height: number, time: string) => `${height}, at ${time}`,
    bestBlockHash: "Best block hash",
    walletCheckedUpTo: "Wallet checked up to",
    walletHeight: (height: number) => `block ${height}`,
    waitingTransactions: "Transactions waiting for a block (this node's view)",
    maybeCancelled: "Blocks the stakers may have cancelled",
    none: "None",
    uncertainBlocks: (n: number) =>
      `${n}: older than this app's checkpoint, so decided by what most of your nodes said, not checked here`,
    paymentsOnTheirWay: "Payments on their way",
    queueIncomplete:
      "A node's list of waiting payments was cut short, so a payment to you may not show until it is in a block.",
    lastSyncWithNews: "Last sync with news",
    lastSync: (time: string, height: number, checked: number, downloaded: number, undone: number) =>
      `${time}: to block ${height}, checked ${checked} block filters, downloaded ${downloaded} blocks${undone > 0 ? `, undid ${undone} in a reorganisation` : ""}`,
    nothingNew: "Nothing new since the wallet was opened.",
    lastSyncProblem: "Last sync problem",
    nodesInUseCount: (n: number) => `Nodes in use (${n})`,
    peersCount: (n: number) => `Peers (${n})`,
    bannedNodes: "Set aside for an hour after sending data that did not check out: {nodes}",
    encryptionLight:
      "Every connection to your nodes is encrypted. Each node proves a key: its identity, kept from one start to the next. If its operator reads you a different key, someone may be in between.",
    encryptionFull:
      "Every connection to other nodes is encrypted. A node we connected to proves its key: its identity, kept from one start to the next. If its operator reads you a different key, someone may be in between. A key from a node or wallet that connected to us isn't an identity: Keystead makes a new one each time.",
    notConnected: "Not connected to any other node.",
    nodesInUse: "Nodes in use",
    address: "Address",
    direction: "Direction",
    theirBlock: "Their block when connected",
    key: "Key",
    clientPeer: "A light wallet or chat app connected to us",
    inboundPeer: "They connected to us",
    outboundPeer: "We connected to them",
    chatRelays: "Chat relays",
    relayKeysIntro:
      "The key each of your chat relays proved when first seen. Chat reads a relay only while it shows the same one. Ask its operator to read theirs out (a Keystead node prints it when it starts); if they don't match, remove the relay.",
    relayKeys: "Chat relay keys",
    notSeenYet: "Not seen yet",
    log: "Log",
    logIntro:
      "What the app has done since the wallet was opened, newest first: the last 500 events, kept in memory only and cleared when the wallet locks. It leaves out addresses, amounts, transaction IDs, passwords and recovery words, and anything that points at your money on the blockchain. It does show when things happened, so share it only with someone you trust, such as a bug report you file yourself.",
    copied: "Copied",
    copyLog: "Copy the log",
    nothingLogged: "Nothing logged yet.",
    logLines: "Log lines",
    console: "Console",
    consoleNeedsFull:
      "The console reads from this computer's own node, so it needs full-node mode. You can switch in Settings, under Connection.",
    consoleIntro:
      "Reads from this computer's own node, for example {info} or {block} followed by a block hash. It cannot send, mine or change anything: payments go through Send money. Nothing typed here is saved.",
    command: "Command",
    running: "Running…",
    run: "Run",
    consoleOutput: "Console output",
  },
  updates: {
    networkNames: {
      mainnet: "mainnet",
      testnet: "test network",
      regtest: "local test network",
    },
    notChecked: "Not checked yet.",
    checkedJustNow: "Checked just now.",
    checkedMinutesAgo: (minutes: number) => `Checked ${minutes} min ago.`,
    checkedHoursAgo: (hours: number) => `Checked ${hours} h ago.`,
    checkedOn: (date: string) => `Checked ${date}.`,
    checkingBuild: "Checking this build…",
    notSwitchedOn: "Updates aren't switched on in this build yet.",
    ready: (version: string) =>
      `Version ${version} is ready. Signed by the Keystead team · signature checked ✓`,
    checkingForNew: "Checking for a new version…",
    upToDate: (checked: string) => `Up to date. ${checked}`,
    heading: "Updates",
    updateNow: "Update now",
    notSwitchedOnTitle: "Updates aren't switched on in this build",
    checking: "Checking…",
    checkNow: "Check now",
    whatsNew: (version: string) => `What's new in ${version}`,
    confirmTitle: (version: string) => `Update to Keystead ${version}?`,
    updating: "Updating…",
    updateAndRestart: "Update and restart",
    notNow: "Not now",
    autoCheck: "Check for updates automatically",
    backgroundNote:
      "New versions download in the background and their signature is checked. Nothing installs until you press Update now.",
    onlyFromApp:
      "Updates only come from inside this app and are always signed by the Keystead team. Never install a Keystead update from a link someone sends you.",
    updateKeystead: "Update Keystead.",
    fromTeam: "From the Keystead team.",
    dismissLabel: "Dismiss this message",
    dismiss: "Dismiss",
    criticalKicker: "Important message from the Keystead team",
    pleaseUpdate: "Please update Keystead",
    remindLater: "Remind me later",
    criticalFine:
      "This message is signed by the Keystead team and was checked by this app. The team never asks for your recovery words or password.",
  },
  details: {
    sent: (amount: string) => `You sent ${amount}`,
    movedToSelfUnknown: "You moved money to another of your own addresses",
    movedToSelf: (amount: string) => `You moved ${amount} to another of your own addresses`,
    mined: (amount: string) => `You earned ${amount} by mining`,
    stakingReward: (amount: string) => `You earned ${amount} for your stakes' votes`,
    staked: (amount: string) => `You moved ${amount} into staking`,
    unstaked: (amount: string) => `You took ${amount} out of staking`,
    onItsWay: (amount: string) => `${amount} is on its way to you`,
    received: (amount: string) => `You received ${amount}`,
    waitingForConfirmation: "Waiting for confirmation",
    confirmingReceived: "Confirming, about a minute. You can't spend it until it is confirmed.",
    confirming: "Confirming, about a minute.",
    confirmed: "Confirmed",
    final: "Final",
    inBlock: (block: number | null) => `In block ${block}.`,
    cantBeReversedSuffix: " It can't be reversed.",
    // Blocks come about a minute apart.
    finalIn: (n: number) =>
      plural("en", n, {
        one: "Final in about a minute: from then on it can't be reversed.",
        other: `Final in about ${n} minutes: from then on it can't be reversed.`,
      }),
    possiblyCancelled: "Possibly cancelled",
    possiblyCancelledText:
      "The stakers may have voted to cancel this block. It is older than where this version of the app starts checking, so it went by what most of your nodes said. Treat this as not final; full-node mode checks for itself.",
    notSpendableYet: "Not spendable yet",
    spendableIn: (n: number) =>
      plural("en", n, {
        one: `Spendable in about ${n} minute (${n} more block).`,
        other: `Spendable in about ${n} minutes (${n} more blocks).`,
      }),
    unstakedUnlock:
      "Unstaked coins unlock about a day later. Earn, in the sidebar, shows exactly when.",
    copyFailed: "Could not copy. Select the ID and copy it by hand.",
    didNotGoThrough: "This payment did not go through",
    noLongerShowing: "No longer showing",
    loading: "Loading…",
    receivedGone:
      "This payment is no longer on its way. Whoever sent it may have cancelled or replaced it. Nothing has left your wallet.",
    ownPaymentDropped:
      "The network dropped it before it reached a block, and the money is shown back in your wallet. Until you make another payment, it could still go through if someone on the network sends it on. Your next payment uses some of the same money, so only one of the two can ever go through, and you can safely send again.",
    notInHistory: "This transaction is not in your wallet's history.",
    toSelfPending:
      "It is waiting for a block again, so how much went to that address and how much came back as change is shown once it is confirmed. Only the network fee left your wallet.",
    onlyFeeLeft: "Only the network fee left your wallet.",
    when: "When",
    to: "To",
    recipientAddress: "Recipient address",
    recipientNotRecorded:
      "Not recorded on this computer. The wallet keeps who you paid only for payments sent from this computer.",
    paidToYourAddress: "Paid to your address",
    networkFee: "Network fee",
    totalLeft: "Total that left your wallet",
    confirmations: "Confirmations",
    transactionId: "Transaction ID",
    copied: "Copied",
    copyId: "Copy ID",
  },
  connection: {
    /**
     * Said wherever light mode can be chosen (ADR 0034, "The limit of a light
     * wallet", as changed by header-v4 §4.6: the votes are checked here now).
     */
    lightWarning:
      "Light mode uses other people's nodes. It checks the mining work and the stakers' votes " +
      "itself, but it can't see everything a full node sees. If every node you use is run by the " +
      "same attacker, or someone with a lot of mining power and old stakers' keys keeps a secret " +
      "chain going for more than about a day, it could be shown payments the rest of the network " +
      "refuses. Keep large amounts in full-node mode. Mining and new staking also need full-node " +
      "mode.",
    /** The honest limit of the check after time away (header-v4 §4.5, "Staleness"). */
    lightAwayNote:
      "After the app has been closed for more than about 9½ hours, it treats the stakers' votes as " +
      "checked only if at least 4 nodes on different networks agree on the newest blocks. That " +
      "makes it harder for one attacker to fool it, but it doesn't prove anything. If too few " +
      "agree, the app treats those blocks as backed by mining only until an app update covers them. " +
      "List at least 4 nodes on different networks to avoid that.",
    /** Said when light mode's list is the built-in seed nodes (ADR 0083). */
    seedsNote:
      "These are Keystead's starting nodes, run by the Keystead project. Add nodes run by other " +
      "people too, so you don't rely on one operator.",
    /** Said beside the switch that makes this computer findable (ADR 0084). */
    acceptNote:
      "Other nodes can then connect to this computer and tell new nodes its internet address, " +
      "which helps the network grow. Your address becomes public. On unless you turn it off.",
    upnpNote:
      "If your router allows it, the app asks it to open a port, so nodes outside your home can " +
      "reach this one. Turn this off to set up your router yourself.",
    legend: "How this app connects",
    full: "Full node on this computer (recommended): checks every block itself",
    light: "Light mode: starts quickly and uses little disk space, using other people's nodes",
    nodesToUse: "Nodes to use",
    nodesToConnect: "Nodes to connect to (optional)",
    nodesHint: "One per line, like 192.0.2.7:39333.",
    helpNetwork: "Help the network: let other nodes connect to this computer",
    openPort: "Open a port on my router automatically (UPnP)",
    countStats: "Count this node in Keystead's network stats",
    reachTitle: "Other nodes can't reach this computer",
    reachBody:
      "The wallet works normally and connects out to other nodes. But nodes outside can't connect in, so this computer doesn't help new nodes find the network, and it can't run as a helper node. Usually Windows Firewall or the router stops them.",
    firewallAllow: "Allow Keystead through Windows Firewall",
    firewallAllowNote: (port: number) =>
      `Windows asks for permission once. The rule lets in only Keystead, on port ${port}, and only on Private networks.`,
    firewallDone: "Keystead is allowed through Windows Firewall on Private networks.",
    privateHow:
      "Windows often sets a home network to Public, where the rule doesn't apply. On a network you trust, such as your home, make it Private: Settings, Network & internet, your Wi-Fi or Ethernet connection, Network profile type, Private.",
    routerHow: (port: number) =>
      `Your router: forward TCP port ${port} to this computer (often under Port forwarding or Virtual server), or turn on UPnP.`,
    manualHow:
      "Rather do it by hand? Windows Security, Firewall & network protection, Allow an app through firewall, Change settings: tick Private next to Keystead (use Allow another app if it isn't listed).",
    otherSystemsHow: (port: number) =>
      `To fix it, allow incoming TCP connections on port ${port} in this computer's firewall, and forward that port to this computer on your router (or turn on UPnP there).`,
    countStatsNote:
      "Once a day this computer connects to one of Keystead's seed servers to say it is online, with a random ID for that day and the release it runs. The seed sees this computer's internet address for that moment, records only its country, and keeps no address; nothing links one day to the next. It's how the Network page counts nodes. Turned off, the daily visit stops too.",
    oneNode:
      "With one node, the pool totals and the staking rate are not shown. Add a second node to see them.",
    save: "Save connection settings",
    restarting: "Restarting…",
    restartNow: "Restart now",
    saved: "Saved.",
    lightAfterRestart: "Light mode starts after a restart.",
    fullAfterRestart: "Full-node mode starts after a restart.",
    nodeListAfterRestart: "The node list is used after a restart.",
    lockedFirstSuffix: " Your wallet is locked first; your money is not affected.",
    saveFirst: "Save your changes first: a restart uses what is saved.",
  },
  addressBook: {
    whoAreYouPaying: "Who are you paying?",
    done: "Done",
    editAddressBook: "Edit address book",
    remove: (name: string) => `Remove ${name}`,
    someoneNew: "+ Someone new",
    saveToAddressBook: "Save to address book",
    theirName: "Their name",
    namePlaceholder: "Name it, like Mom or Savings",
    labelFor: (address: string) => `Label for ${address}`,
    labelPlaceholder: "Label, like Rent or Mining",
    saveLabel: "Save label",
    myAddresses: "My addresses",
    noLabel: "No label",
    shownNow: "Shown now",
    paid: "Paid",
    notPaidYet: "Not paid yet",
    showAddress: "Show this address",
    changeLabel: "Change label",
    addLabel: "Add a label",
    labelForNew: "Label for a new address",
    newAddress: "New address",
    privacyNote:
      "Using a fresh address for each person keeps your history more private. Every address comes from your one recovery phrase, and labels stay on this computer.",
  },
  sendChoices: {
    customRateError: (max: number) =>
      `Enter a whole number of base units per byte, from 1 to ${max}.`,
    legend: "Fee and coins (Advanced)",
    networkFee: "Network fee",
    low: "Low",
    lowHint:
      "1 base unit per byte, the network minimum. When the network is busy the payment may wait, or be dropped and not sent at all; the money then comes back to your wallet.",
    normal: "Normal",
    normalHint: "2 base units per byte. What Simple mode uses.",
    high: "High",
    highHint: "5 base units per byte. Ahead of lower fees when blocks are full.",
    custom: "Custom",
    customHint: (max: number) => `Your own rate, from 1 to ${max} base units per byte.`,
    feeRate: "Fee rate (base units per byte)",
    chooseCoins: "Choose which coins to spend",
    chooseCoinsHint: "Otherwise the wallet picks the fewest coins needed.",
    yourCoins: "Your coins",
    privacyNote:
      "Spending several coins together shows anyone looking at the blockchain that they belong to the same person. All the coins you tick are spent; anything left over comes back to you as change.",
    loadingCoins: "Loading your coins…",
    noCoins: "You have no coins yet.",
    confirmations: (n: number) => `${n} confirmations`,
    maturing: (blocks: number) => `Mining reward, spendable in ${blocks} more blocks`,
    unlocking: (blocks: number) => `Unstaked, spendable in ${blocks} more blocks`,
    coinsChosen: (n: number) =>
      plural("en", n, {
        one: `${n} coin chosen: {total}, before the fee.`,
        other: `${n} coins chosen: {total}, before the fee.`,
      }),
  },
  signMessage: {
    copyFailed: "Could not copy. Select the signature and copy it by hand.",
    signWarning:
      "Only sign words you wrote yourself and understand. A signature can't move money, but it can be used to claim you agreed to something.",
    signWith: "Sign with this address of yours",
    message: "Message",
    messageHint: (count: number) =>
      `Up to 1,000 characters (${count} so far). It is signed exactly as written.`,
    approveNote:
      "Your computer then asks you, in a window of its own, to approve these exact words. Nothing is signed until you approve it there.",
    sign: "Sign",
    signature: "Signature",
    signatureHint: "Send this with the message and your address.",
    copied: "Copied",
    copySignature: "Copy signature",
    theirAddress: "Their address",
    theMessage: "The message",
    theMessageHint:
      "Exactly as they sent it: every space and line counts. Line breaks are read as plain line breaks (LF).",
    theSignature: "The signature",
    check: "Check",
    valid:
      "✓ Valid. This message was signed by whoever controls this address. Anyone can pass on a signature, though: to check that the person you're talking to owns the address, ask them to sign a phrase you choose.",
    notValid:
      "✗ Not valid. The signature does not match this message and address. Do not rely on it.",
    heading: "Sign or verify a message",
    intro: "Prove you own an address without moving any money, or check someone else's proof.",
    signOrVerify: "Sign or verify",
    signWithMine: "Sign with my address",
    verifyOther: "Verify someone else",
  },
  scanQr: {
    paymentIntro:
      "Point the camera at an address or payment request, or use a picture of one. You will still check everything before anything is sent.",
    cameraNotAllowed:
      "Camera access was not allowed. You can allow it in your system settings, or use a picture instead.",
    cameraFailed: "The camera could not be started. You can use a picture instead.",
    noCodeFound:
      "No QR code was found in that picture. Try a closer picture, or crop it to just the code.",
    heading: "Scan a QR code",
    startingCamera: "Starting the camera…",
    useCamera: "Use the camera",
    cameraOn: "Camera on",
    cameraView: "Camera view",
    choosePicture: "Choose a picture",
    pasteHint: "Or paste a screenshot here (Ctrl+V).",
    close: "Close",
  },
  rawTransaction: {
    kinds: {
      pay: "Payment",
      stake: "Stake",
      unbonding: "Unstaked, unlocking",
      data: "Data (no coin)",
      extension: "Reserved for a later upgrade",
    },
    notOnNode:
      "This computer's node does not have this transaction right now. If it just confirmed, try again in a moment.",
    copied: "Copied.",
    copyFailed: "Could not copy. Select the text and copy it by hand.",
    saved: "Saved.",
    label: "Raw transaction",
    hide: "Hide the raw transaction",
    show: "Show the raw transaction",
    summary: (size: number, version: number, lockTime: number) =>
      `${size} bytes · version ${version} · lock time ${lockTime}`,
    coinbaseSuffix: " · a block reward: it spends no coins",
    spends: "Spends",
    inputs: "Inputs",
    yourCoin: (amount: string | null) => `Your coin, ${amount} KSTD`,
    notYourCoin: "Not your coin",
    pays: "Pays",
    outputs: "Outputs",
    yoursSuffix: " · yours",
    rewardsTo: "Rewards to {address}",
    hex: "Hex",
    copyHex: "Copy hex",
    saveFile: "Save as a file",
  },
  notices: {
    neverAsks:
      "Keystead never sends a notification asking for your recovery words or password. If you see one, it is a scam.",
    heading: "Notifications",
    backToWallet: "Back to wallet",
    empty: "No notifications since you opened the wallet.",
    security: "Security",
    isNew: "(new)",
    openSettings: "Open Settings",
    openChat: "Open chat",
    listScope:
      "This list covers the time the wallet has been open, and is cleared when you lock it.",
  },
};
