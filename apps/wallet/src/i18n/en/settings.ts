import { plural } from "../plural";

// Strings for screens/Settings.tsx.
export const settings = {
  title: "Settings",
  backToWallet: "Back to wallet",
  sectionsLabel: "Settings sections",
  sections: {
    security: "Security & recovery",
    spending: "Spending safety",
    display: "Display",
    notifications: "Notifications",
    chat: "Chat",
    connection: "Connection",
    coins: "Coins",
    about: "About & updates",
  },
  password: "Password",
  saved: "Saved.",
  save: "Save",
  cancel: "Cancel",
  turnOnAdvanced: "To see or change them, turn on Advanced mode.",
  limits: {
    dollarsTitle: "All coins, in dollars",
    dollarsNote: "Counted across every coin with a price, at the median of several exchanges.",
    kstdTitle: "KSTD, until it has a market price",
    kstdNote: "Until KSTD has a market price, KSTD payments count here instead, in KSTD.",
    noLimit: "No limit",
    perDay: (amount: string) => `${amount} in any 24 hours`,
    neverWait: "Never wait",
    orMore: (amount: string) => `${amount} or more`,
    savedLater: (time: string) =>
      `Saved. Anything stricter applies now; the looser part takes effect on ${time}. You can cancel it until then.`,
    savedPendingCancelled: "Saved. It applies now, and the change that was waiting is cancelled.",
    savedNow: "Saved. It applies now.",
    cancelled: "Cancelled. Your settings stay as they are.",
    sendingLimitLabel: "Sending limit:",
    leftNow: (amount: string) => `${amount} left right now`,
    largeWaitLabel: "Large payments to new addresses wait 24 hours:",
    pending: (time: string, limit: string, large: string) =>
      `Waiting to take effect on ${time}: sending limit ${limit}; large payments ${large}.`,
    notYou: "If you did not ask for this, or someone told you to, cancel it.",
    cancelChange: "Cancel this change",
    sendingLimit: "Sending limit",
    recommended: (choice: string) => `${choice} (recommended)`,
    countsAsLarge: "Payments that count as large",
    passwordHint: "Needed only to make things looser.",
  },
  prices: {
    stopsOnUndo: (time: string) =>
      `Prices stop being fetched on ${time}. You can turn them back on until then.`,
    fetchedAgain: "Prices are fetched again.",
    title: "Prices",
    fetched: "Prices are fetched from several exchanges every few minutes.",
    notFetched: "Prices are not being fetched.",
    offTakesTime:
      "Turning this off takes 24 hours and needs your password: it protects your daily limit.",
    stopsOn: (time: string) => `Prices stop being fetched on ${time}.`,
    notYou: "If you did not ask for this, or someone told you to, keep them on.",
    keepFetching: "Keep fetching prices",
    stop: "Stop fetching prices",
    fetchAgain: "Fetch prices again",
  },
  spending: {
    title: "Spending safety",
    intro:
      "These protect you if someone rushes or tricks you into sending money. Making them stricter works at once. Making them looser needs your password and takes 24 hours, so nobody can talk you into it on the phone.",
    paused: "Sending is paused because the safety record was reset.",
    startsOn: (time: string) => `It starts again on ${time}.`,
    startsAfterSync: "It starts again 24 hours after the wallet next catches up with the network.",
  },
  display: {
    title: "Display",
    advanced: "Advanced mode: also fees, technical details and logs",
    textSize: "Text size",
    highContrast: "High contrast",
    theme: "Theme",
    themeSystem: "Same as this computer",
    themeLight: "Light",
    themeDark: "Dark",
  },
  notifications: {
    title: "Notifications",
    intro:
      "The wallet raises these itself while it is open. No server is involved, so nobody else learns when you get paid.",
    received: "Money received",
    rewards: "Each mining or staking reward",
    amounts: "Show amounts in notifications (they can appear on a locked screen)",
    chat: "New chat messages (who wrote, never what they wrote)",
    security:
      "Security: scheduled payments ready, safety-setting changes, paused sending (always on)",
  },
  chat: {
    title: "Chat",
    notSetUp: "Chat isn't set up on this computer. Open the Chat tab to set it up.",
    nameSaved: "Name saved.",
    nameLabel: "Your name in chat",
    nameHint: "People you chat with see this.",
    saveName: "Save name",
    relays: "Relays",
    relaysSaved: "Relays saved. Your contacts are told about the change.",
    saveRelays: "Save relays",
    backupPending: "Your contacts are backed up, encrypted, on your relays once chat has synced.",
    backedUpAt: (time: string) =>
      `Your contacts were last backed up, encrypted, on your relays at ${time}.`,
  },
  connection: {
    title: "Connection",
    offline: "Not connected right now · the wallet keeps trying",
    connectedTo: (n: number) =>
      plural("en", n, { one: `Connected to ${n} node`, other: `Connected to ${n} nodes` }),
    syncing: (nodes: string) => `${nodes} · catching up`,
    stuck: (nodes: string) => `${nodes} · no new blocks for a while`,
    upToDate: (nodes: string) => `${nodes} · up to date`,
    checking: "Checking…",
    turnOnAdvanced: "To see or change how it connects, turn on Advanced mode.",
    runningNow: "Running now: {mode}.",
    light: "light mode, using other people's nodes",
    full: "full node on this computer",
  },
  security: {
    title: "Security",
    neverAsks:
      "Keystead never asks for your recovery words or password in a message, an email or a call.",
    checkup: "Recovery words check-up",
    lastChecked: (date: string) =>
      `Last checked: ${date}. Do it once a year so you know your paper copy works.`,
    never: "never",
    checkWords: "Check my recovery words",
    passwordIntro:
      "Make sure you still have your recovery words written down. The words are not shown; you type a few of them from your paper copy.",
    yourPassword: "Your password",
    continue: "Continue",
    wordNumber: (n: number) => `Word number ${n}`,
    check: "Check",
    noMatch: "That does not match. Check your paper copy and try again.",
    passed: "Your recovery words are correct. Keep the paper somewhere safe.",
  },
  passwordChange: {
    tooShort: "The new password needs at least 8 characters.",
    differ: "The two new passwords are not the same.",
    title: "Changing your password",
    about:
      "The password protects this wallet on this computer. Changing it doesn't change your recovery words. A new password needs at least 8 characters.",
    change: "Change password",
    done: "Your password was changed. Use the new one from now on.",
    current: "Current password",
    new: "New password",
    again: "The new password again",
  },
  bitcoin: {
    title: "Bitcoin",
    intro:
      "Hold bitcoin in this wallet with the same recovery phrase. For now it works on test networks only, while it is being checked.",
    use: "Use Bitcoin in this wallet",
    offNeedsPassword:
      "Turning Bitcoin off needs your password, and waits until every swap is done.",
    keepOn: "Keep Bitcoin on",
    turnOff: "Turn Bitcoin off",
    tray: "Keep running in the tray when the window is closed",
    trayNote: "While a swap is open the app always keeps running in the tray, so it can finish it.",
  },
  litecoin: {
    title: "Litecoin",
    intro:
      "Hold litecoin in this wallet with the same recovery phrase. For now it works on test networks only, while it is being checked.",
    use: "Use Litecoin in this wallet",
    offNeedsPassword:
      "Turning Litecoin off needs your password, and waits until every Litecoin swap is done.",
    keepOn: "Keep Litecoin on",
    turnOff: "Turn Litecoin off",
  },
  solana: {
    title: "Solana",
    intro:
      "Hold SOL in this wallet with the same recovery phrase (the same address Phantom shows). For now it works on Solana's test network only.",
    privacy:
      "Your balance is asked of Solana servers run by different companies, and shown only when two of them agree. While the app is open, they see your SOL address and your internet (IP) address about every 30 seconds. It is the same SOL address Phantom shows on Solana's main network, so they could link the two.",
    use: "Use SOL in this wallet",
  },
  ethereum: {
    title: "Ethereum and USD Coin",
    intro:
      "Hold ETH and USDC in this wallet with the same recovery phrase (the same address MetaMask shows). For now it works on Ethereum's test network (Sepolia) only.",
    privacy:
      "Your balances are asked of Ethereum servers run by different companies (PublicNode, Tenderly and 1RPC), and shown only when two of them agree. While the app is open, they see your Ethereum address and your internet (IP) address about every 30 seconds. It is the same address MetaMask shows on Ethereum's main network, so they could link the two.",
    usdcFreeze: "USDC's issuer, Circle, can freeze the USDC in any address.",
    use: "Use ETH and USDC in this wallet",
  },
  monero: {
    chooseMonth: "Choose a month and year.",
    searchingAgain: "Looking for your XMR again from then.",
    title: "Monero",
    intro:
      "Hold XMR in this wallet with the same recovery phrase (Cake Wallet finds the same money). For now it works on Monero's test network (stagenet) only.",
    nodes:
      "The wallet downloads Monero blocks from public nodes run by four different people (monerodevs, Seth For Privacy, boldsuck and xmr-tw), uses them only when two agree, and finds your money on this computer: your private view key never leaves it. The nodes see your internet (IP) address. When you pay, they see which coins your payment mixes with; on the test network this goes over a plain connection, which anyone on your network could watch.",
    use: "Use XMR in this wallet",
    scanFrom: (block: string) =>
      `Looking for your XMR from Monero block ${block}. If money you had before then is missing, search earlier.`,
    searchFrom: "Search from about",
    searchEarlier: "Search earlier",
    exportKeys: "Export Monero keys…",
    ownNodeTitle: "Your own Monero node",
    ownNodeHelp:
      "If you run a Monero node (monerod) yourself, enter its address: https://, or plain http:// only for a node on this computer. The wallet then asks only that node and trusts its answers alone; the public nodes aren't asked at all. Because of that trust, using a node needs your password and takes effect 24 hours later. Going back to the public nodes is at once.",
    ownNodeLabel: "Node address",
    ownNodeSave: "Use this node",
    ownNodeClear: "Use the public nodes",
    ownNodeInUse: (url: string) => `Using your own node: ${url}`,
    /** A node chosen, waiting out its 24 hours (XMR review #3). */
    ownNodeWaiting: (url: string, at: string) =>
      `Your own node ${url} will be used from ${at}. If you didn't choose it, cancel it now.`,
    ownNodeCancel: "Cancel this change",
  },
};
