// Strings for screens/Stake.tsx, Mine.tsx, MineAsic.tsx.
import { plural } from "../plural";

export const earn = {
  comingSoon: "Coming soon",
  stake: {
    aboutAMinute: "about a minute",
    aboutMinutes: (n: number) =>
      plural("en", n, { one: `about ${n} minute`, other: `about ${n} minutes` }),
    aboutHours: (n: number) =>
      plural("en", n, { one: `about ${n} hour`, other: `about ${n} hours` }),
    aboutDays: (n: number) => plural("en", n, { one: `about ${n} day`, other: `about ${n} days` }),
    startText: (startBlock: string, wait: string, minStakes: number, lockBy: string, age: string) =>
      `Staking rewards start at block ${startBlock}, in ${wait}, once at least ${minStakes} stakes count. You can stake now: stakes confirmed by block ${lockBy} (${age} before) are old enough to earn from the start.`,
    finalityOn: "This computer also signs your stake's finality votes, which make blocks final.",
    finalityWatching: (wait: string) =>
      `Checking that no other computer signs with your staking key before this one starts (${wait}). If another computer with your recovery words signs, this one stops by itself. Two started at the same moment could still both sign, so keep signing to one computer.`,
    finalityConfirmingGroups: (groups: number) =>
      `Before it signs, this wallet waits until computers in 4 different networks confirm the chain (${groups} so far).`,
    finalityConfirming: (groups: number, seeds: number) =>
      `Before it signs, this wallet waits until computers in 4 different networks confirm the chain (${groups} so far), or 2 Keystead seed servers do (${seeds} so far).`,
    finalityNoSeeds: (groups: number) =>
      `This wallet isn't signing yet. Before it signs, computers in 4 different networks, or 2 Keystead seed servers, must confirm the chain. So far ${groups} confirm it, and no seed server can be reached. It starts by itself once it reaches them. Check your internet connection.`,
    finalityConflict:
      "This wallet isn't signing: a computer it connects to shows a different version of the chain. It waits until none does, then checks again before it signs.",
    finalityWatchingLong: (wait: string) =>
      `First time signing on this computer, so it checks for longer that no other computer signs with your staking key (${wait}). If another computer with your recovery words signs, this one stops by itself. Keep signing to one computer.`,
    finalityStopped:
      "Finality signing stopped: your staking key signed a vote on another computer. Only one computer may sign at a time, or your stake can be burned. Stop signing on the other computer first, then sign on this one.",
    finalityOff:
      "This computer doesn't sign your stake's finality votes (the votes that make blocks final). Exactly one computer should sign for your stake: choose this one only if no other computer with your recovery words does.",
    staked: "Staked",
    unlockingStarted: "Unlocking started",
    stakedDone: (amount: string) =>
      `${amount} KSTD is being locked. It shows as staked once the network confirms it, usually within a minute or two.`,
    unlockingDone: (amount: string, wait: string) =>
      `${amount} KSTD is unlocking. You can spend it in ${wait}.`,
    done: "Done",
    checkStake: "Check before you stake",
    checkUnstake: "Check before you unstake",
    stakeConfirm: (fee: string, wait: string) =>
      `You are locking {amount} into staking, with a network fee of ${fee} KSTD. The coins stay yours, but you cannot spend them while they are staked. To get them back you unstake, and unlocking takes ${wait}.`,
    unstakeConfirm: (fee: string, wait: string) =>
      `You are unlocking this stake. After the network fee of ${fee} KSTD, {amount} will be spendable in ${wait}. Until then it cannot be spent, and it cannot be staked again.`,
    goBack: "Go back",
    approveInWindow: "Approve it in the window that opened…",
    stakeNow: "Stake now",
    unstakeNow: "Unstake now",
    notVerified: " (shown by nodes, not verified)",
    needsFullNode:
      "Staking needs full-node mode. Staked coins earn by voting on new blocks, and in light mode this app cannot check the blocks it would vote on. You can switch in Settings, under Connection. Coins you already staked stay yours, and you can still unlock them.",
    howMuch: "How much do you want to stake?",
    intro: (wait: string) =>
      `Staking locks some of your coins to help keep the Keystead network secure. Locked coins stay in your wallet and stay yours. You can unlock them whenever you like; unlocking takes ${wait}.`,
    aboutADay: "about a day",
    rewardsOff:
      "Staking rewards are not switched on yet in this version. You can stake and unstake to try it out, but staked coins earn nothing for now.",
    rateUnavailable:
      "The current staking rate is not available right now. Your stakes are paid each time one of their votes goes into a block, so keep the app open.",
    paysOnceVoting:
      "Staking pays once voting starts on this network. Until then staked coins earn nothing.",
    paysAbout: (apr: string, unverified: string) =>
      `Staking pays about ${apr}% a year right now${unverified}. The rate goes down as more people stake and up as fewer do. Your stakes are paid each time one of their votes goes into a block, so keep the app open.`,
    amountLabel: "How much to stake (KSTD)",
    amountHint: (min: string, max: string) =>
      `At least ${min} KSTD. You can stake up to ${max} KSTD, less a small network fee.`,
    nameLabel: "Name your stake (optional)",
    nameHint: "So you remember what it's for, like Holiday. Only on this computer.",
    review: "Review",
    stakeFallbackName: "Stake",
    rename: "Rename",
    nameIt: "Name it",
    stakeName: "Stake name",
    saveName: "Save name",
    amount: "Amount",
    perYear: "Estimated per year",
    perYearAbout: (amount: string) => `about ${amount} KSTD`,
    nothingYet: "Nothing yet",
    earnsBy: "Earns by",
    thisComputer: "This computer",
    howItEarns: "How it earns",
    whileOpen: "While the app is open",
    whileOpenText: "This computer votes for the stake. Keep the app open to earn.",
    helperNode: "Helper node",
    helperNodeText:
      "An always-on computer you choose votes for you, for a small fee. Your coins never leave your wallet.",
    stakeMore: "Stake more: make a new stake",
    stakeDetailsLabel: "Stake details",
    stakeDetails: (id: string, lockedAt: number, countsFrom: number) =>
      `${id} · locked in block ${lockedAt} · counts from block ${countsFrom}`,
    unstakeNote: (wait: string) =>
      `Unstaking stops earning right away. The coins become spendable in ${wait}.`,
    unstake: "Unstake",
    title: "Earn by staking",
    moreWaysLabel: "More ways to earn:",
    moreWays: "{label} put coins in a pool and earn trading fees",
    atAGlance: "Staking at a glance",
    stakedFigure: "Staked",
    available: "Available to stake",
    currentRate: "Current rate",
    rateAYear: (apr: string) => `${apr}% a year`,
    notPayingYet: "Not paying yet",
    changesWithStake: (unverified: string) => `Changes with how much is staked${unverified}`,
    startsWithVoting: "Starts once voting starts",
    earnedSoFar: "Earned so far",
    rewardsEarned: "Staking rewards earned",
    yourStakedCoins: "Your staked coins",
    yourStakes: "Your stakes",
    lightNoVotes:
      "In light mode your stakes do not vote, so they earn nothing. To earn, switch to full-node mode in Settings, under Connection. Your staked coins stay yours either way.",
    votingUnknown: "Whether voting has started is not known right now.",
    votingOn: (n: number) =>
      plural("en", n, {
        one: `Voting is on. Your stakes have voted ${n} time since you opened the wallet. Keep the app open: your stakes can only vote while it is running.`,
        other: `Voting is on. Your stakes have voted ${n} times since you opened the wallet. Keep the app open: your stakes can only vote while it is running.`,
      }),
    votingNotStarted: (minStakes: number) =>
      `Voting has not started on this network yet. It begins once at least ${minStakes} stakes are old enough to count.`,
    nothingStaked: "Nothing staked.",
    startsCountingIn: (wait: string) => `Starts counting in ${wait}`,
    counting: "Counting",
    newStake: "+ New stake",
    splitNote: "Split your coins into stakes for different goals. Each one earns on its own.",
    unlocking: "Unlocking",
    nothingUnlocking: "Nothing unlocking.",
    spendableIn: (wait: string) => `Spendable in ${wait}`,
    yourHelperNode: "Your helper node {soon}",
    helperNodeIntro:
      "Have a computer that's always on? Run a helper node so other people can earn through you, and earn a fee on their rewards.",
    laterVersion: "Opens in a later version",
    runHelperNode: "+ Run a helper node",
    pickHelper: "Pick a helper",
    noHelpers: "No helper nodes are registered on the network yet.",
    feeChip: (pct: string) => `${pct}% fee`,
    founderRun: "Founder-run",
    carried: (carried: number, seats: number) => `${carried} of ${seats} votes carried this epoch`,
    noSeatsYet: "No votes due yet this epoch",
    helperStatus: {
      working: "Working",
      starting: "Starts at the next daily checkpoint",
      degraded: "Missed its votes: earns no fee for now",
      "not working": "Not working",
      retiring: "Retiring",
    },
    helperFull: "Full",
    feeLineHelper: (pct: string) =>
      `Fees: 1% network fee (dev fund and liquidity pool) plus ${pct}% helper fee, taken from rewards only.`,
    feeLineOpen: "Fees: 1% network fee (dev fund and liquidity pool), taken from rewards only. Keep the app open to earn.",
    movesTo: (name: string, wait: string) => `Moves to ${name} in ${wait}, at the next daily checkpoint.`,
    comesBack: (wait: string) => `Comes back to this computer in ${wait}, at the next daily checkpoint.`,
    notDelegable: "This stake's votes are signed by another key, so its helper can't be changed here.",
    checkDelegate: "Hand votes to a helper",
    checkRevoke: "Take votes back",
    delegateConfirm: (name: string, pct: string, fee: string, wait: string) =>
      `{amount} stays in your wallet, and only you can unstake it. ${name} signs its block votes and keeps ${pct}% of each vote's reward. Starts in ${wait}. Network fee: ${fee} KSTD.`,
    revokeConfirm: (fee: string, wait: string) =>
      `{amount} goes back to voting from this computer in ${wait}. Keep the app open to earn. Network fee: ${fee} KSTD.`,
    delegateNow: "Hand over votes",
    revokeNow: "Take back",
    commissionLabel: "Commission",
    votesCarriedLabel: "Votes carried · epoch",
    selfStakeLabel: "Self-stake",
    capacityLabel: "Capacity (toward the cap)",
    nearlyFull: (pct: number) => `${pct}% — nearly full`,
    verifiedTitle: "Verified from the chain",
    verifiedNote:
      "All figures are verified from the chain (✓). Capacity shows how close a helper is to the cap: a nearly full one can't take much more.",
    chosenHelper: "Chosen",
    delegateTo: (name: string) => `Delegate to ${name}`,
    rowHelper: "Helper",
    rowCommission: (pct: string) => `${pct}% of each vote's reward`,
    rowTakesEffect: "Takes effect",
    rowIn: (wait: string) => `in ${wait}`,
    noPasswordNote: "No password needed: this moves no coins, it only sets who signs your votes.",
    burnedLabel: "Burned stake",
    burned: "{amount} of your stake was burned and can't be recovered.",
    burnedWhy:
      "Your staking key signed two votes that contradict each other. That happens when the same recovery words sign on two computers at once, so let only one computer stake.",
    finalitySigning: "Finality signing",
    signingOn: "Finality signing: on.",
    signingOff: "Finality signing: off.",
    signingStarting: (detail: string) => `Finality signing: starting. ${detail}`,
    changeInAdvanced: "To change it, turn on Advanced mode.",
    stopSigning: "Stop signing on this computer",
    signHere: "Sign on this computer",
    movingSigning:
      "Moving signing to another computer: stop signing here first, then save this computer's signing history, and load it on the other computer before signing there.",
    historySaved: "Signing history saved.",
    historyLoaded: (votes: number, epoch: number) =>
      plural("en", votes, {
        one: `Loaded ${votes} finality vote, up to epoch ${epoch}.`,
        other: `Loaded ${votes} finality votes, up to epoch ${epoch}.`,
      }),
    saveHistory: "Save signing history",
    loadHistory: "Load signing history",
    signingHistory: "Signing history",
    breakdown: "Staking breakdown",
    networkStake: "Voting stake on the whole network: {value}{note}",
    notAvailable: "not available",
    startsVotingLater: " (it starts voting once voting begins)",
    yearlyRate: "Yearly rate for stakes that vote: {value}",
    votesSinceOpened: (n: number) => `Votes by your stakes since the wallet was opened: ${n}`,
    stakeTiming: (age: number, unlock: number) =>
      `Stakes count ${age} blocks after they are locked; unstaked coins unlock after ${unlock} blocks.`,
  },
  mine: {
    billion: (n: string) => `${n} billion`,
    million: (n: string) => `${n} million`,
    thousand: (n: number) => `${n} thousand`,
    shares: (accepted: string, rejected: string) =>
      `Shares: ${accepted} accepted · ${rejected} rejected`,
    pausedBattery:
      "Paused while your computer runs on battery. Mining continues when you plug it in.",
    pausedHot: "Paused to let your computer cool down. Mining continues by itself.",
    paused: "Paused.",
    copyFailed: "Could not copy. Select the text and copy it by hand.",
    earnByMining: "Earn by mining",
    needsFullNode:
      "Mining needs full-node mode: a miner builds new blocks, so it needs this computer's own copy of the blockchain. You can switch in Settings, under Connection.",
    checking: "Checking…",
    title: "Mine",
    stopMining: "Stop mining",
    startMining: "Start mining",
    stop: "Stop",
    start: "Start",
    miningOn: "Mining is on",
    miningOff: "Mining is off",
    usesBoth:
      "Uses your processor and graphics card. Pauses automatically on battery or if your computer gets too warm.",
    usesCpu: "Uses your processor. Pauses automatically on battery or if your computer gets too warm.",
    preparing: "Getting ready to mine. This takes a few seconds.",
    lowMemoryFree: (gb: string) =>
      `Mining in the slower low-memory mode. Free about ${gb} GB more memory (close other programs), then stop and start mining to switch to fast mode.`,
    lowMemoryNeeds: (gb: string) =>
      `Mining in the slower low-memory mode: fast mode needs about ${gb} GB of free memory and couldn't get it. Close other programs, then stop and start mining.`,
    threadsSuggestion: (n: number) =>
      plural("en", n, {
        one: `Your processor's cache suits about ${n} mining thread.`,
        other: `Your processor's cache suits about ${n} mining threads.`,
      }),
    pausedCap: "Paused: lane cap",
    pausedHeadline: "Paused",
    preparingHeadline: "Getting ready",
    laneCpu: "RandomX (CPU)",
    laneGpu: "KawPow (GPU)",
    atCap: (lane: string) =>
      `${lane} is at its 40-block cap: this kind of mining found 40 of the last 100 blocks, the most the network allows at once.`,
    capTryGpu: "KawPow (GPU) still has room: switch on your graphics card under Details below.",
    capTryGpuSimple: "KawPow (GPU) still has room: you can switch on your graphics card in Advanced mode.",
    capTryCpu: "RandomX (CPU) still has room: switch on processor mining under Details below.",
    capTryCpuSimple: "RandomX (CPU) still has room: you can switch on processor mining in Advanced mode.",
    capOtherOn: (lane: string) => `${lane} keeps mining.`,
    capWait: "Mining starts again by itself as soon as that share drops. Nothing needs doing.",
    gpuStates: {
      dag: "Graphics card: building its dataset (DAG)… This takes a minute or so when mining starts and about every 5 days.",
      capped: "Graphics card: waiting, KawPow is at its cap",
      hot: "Graphics card: paused to cool down",
      battery: "Graphics card: paused on battery",
      paused: "Graphics card: paused",
      problem: "Graphics card: hit a problem, trying again",
      waiting: "Graphics card: waiting for work",
      mining: "Graphics card: mining",
    },
    gpuHot:
      "The graphics card is paused to cool down. The processor keeps mining, and the card starts again by itself.",
    gpuBattery: "The graphics card is paused while your computer runs on battery.",
    /** Simple mode, before launch (ADR 0126): the date and time in UTC, then the local time. */
    launchWaiting: (date: string, time: string, local: string) =>
      `Mining starts at launch: ${date}, ${time} UTC (${local} your time). Your miner will start by itself.`,
    /** Simple mode, the first minutes after launch, until block 1 exists. */
    launchArriving: "Launch signal arriving, mining starts in a moment.",
    problem: (problem: string) => `Mining hit a problem: ${problem}`,
    gpuProblem: (problem: string) => `The graphics card hit a problem: ${problem}`,
    gpuNoTempSimple:
      "Your graphics card can mine too, but its driver doesn't report its temperature, so this app can't pause it when it runs hot. It stays off unless you turn it on in Advanced mode.",
    usesBothNote:
      "Mining uses your processor and your graphics card. Each one pauses by itself if it gets too hot.",
    whereCoinsAppear:
      "Coins you earn appear on the Home screen under \"Not spendable yet\" and move to \"You can spend now\" about 100 minutes after each block is found. Mining stops when you lock the wallet or close the app.",
    miningNow: "Mining now",
    usingThreads: (threads: number, max: number) =>
      `Using ${threads} of your processor's ${max} threads`,
    speed: (tries: string) => `Speed: ${tries} tries per second`,
    eachTry: "Each try is one guess at the next block. More tries, more chances.",
    blocksFound: (n: number) => `Blocks found since you started: ${n}`,
    cpuTemperature: (degrees: string) => `Processor temperature: ${degrees} °C`,
    pausesAbove85: "Mining pauses by itself above 85 °C.",
    gpuSpeed: (tries: string) => `Graphics card: ${tries} tries per second`,
    gpuBlocksFound: (n: number) => `Blocks found by the graphics card: ${n}`,
    howToMine: "How do you want to mine?",
    joinPool: "Join a pool {soon}",
    joinPoolText: "Small, steady payouts. You share rewards with other miners. Best for most people.",
    mineSolo: "Mine solo",
    mineSoloText: "Keep the whole block reward when you find one, but you could wait days or weeks.",
    pools: "Pools",
    /** Mainnet and any network whose pools aren't open: no invented pools. */
    poolsNotOpen:
      "Pools aren't open on this network yet, so there are none to choose. Start mines solo with this computer.",
    colPool: "Pool",
    colPower: "Pool power",
    colFee: "Fee",
    colShare: "Network share",
    colMiners: "Miners",
    colMinPayout: "Min payout",
    poolsYouCanJoin: "Pools you can join",
    largePool:
      "This pool finds a large share of blocks. Picking a smaller pool helps keep Keystead decentralized, and your payouts stay about the same over time.",
    poolFees:
      "Pool fees are taken from the pool's rewards. The official Keystead pool's 1% goes to the dev fund and liquidity pool.",
    poolPays:
      "The official pool pays KSTD, BTC and LTC. Monero miners can also merge-mine Keystead through P2Pool, which pays XMR straight to their own Monero address.",
    poolPaysMainnet:
      "The official pool pays KSTD on every lane, mining machines included. Monero miners can also merge-mine Keystead through P2Pool, which pays XMR straight to their own Monero address.",
    // Mainnet: no pool to suggest yet.
    soloLuckNoPools:
      "Solo mining is luck-based. You might find a block tomorrow or go a month without one.",
    soloLuck:
      "Solo mining is luck-based. You might find a block tomorrow or go a month without one. If you'd rather earn a little every day, join a pool.",
    details: "Details",
    threadsLabel: "Processor threads to use",
    threadsHint: (max: number, threads: number) =>
      `1 to ${max}. Leave empty for ${threads}, which keeps the computer comfortable to use.`,
    stopCpu: "Stop mining on the processor",
    mineCpu: "Mine on the processor",
    intensityLabel: "Graphics card intensity",
    intensityHint: "Lower keeps the screen smoother while the card mines, at about the same speed.",
    intensityLow: "Low",
    intensityMedium: "Medium",
    intensityHigh: "High",
    graphicsCard: "Graphics card",
    gpuIntro: "Mines a second way (KawPow) beside the processor, and pauses by itself above 85 °C.",
    gpuNoTemp:
      " Its driver doesn't report its temperature, so this app can't pause it when it runs hot: keep an eye on it yourself.",
    stopOn: (name: string) => `Stop mining on ${name}`,
    mineOnStopOther: (name: string) => `Mine on ${name} (stop the other card first)`,
    mineOn: (name: string) => `Mine on ${name}`,
    intensityIs: (intensity: string) => `Intensity: ${intensity}`,
    gpuTemperature: "Graphics card temperature: {value}",
    notReportedByDriver: "not reported by its driver",
    cpuPoolLabel: "Pool address for the processor (RandomX)",
    gpuPoolLabel: "Pool address for the graphics card (KawPow)",
    poolHint: (name: string) => `${name}.`,
    againstNode: "Mining against: this wallet's node",
    algorithm: (algorithm: string) => `Algorithm: ${algorithm} (CPU)`,
    modeFast: "Mode: fast (2.3 GB of memory)",
    modeLowMemory: "Mode: low-memory (256 MB)",
    cpuTemperatureIs: "Processor temperature: {value}",
    notReportedByComputer: "not reported by this computer",
    pausesOn: "Pauses on battery power and above 85 °C",
    otherComputer: "Mine on another computer",
    otherComputerText:
      "{miner} is Keystead's command-line miner for rigs and servers: no fee, and it never needs your keys. These settings pay this wallet's current receive address. Save them as {file} next to the program. It mines against a Keystead node ({node}), not this app.",
    exportSettings: "Export my settings for kstd-miner",
    copied: "Copied",
    copySettings: "Copy settings",
  },
  asic: {
    lanes: {
      sha256d: {
        title: "SHA-256 machines",
        examples: "the kind that mine Bitcoin, such as an Antminer S19 or a Bitaxe",
      },
      scrypt: {
        title: "Scrypt machines",
        examples: "the kind that mine Litecoin and Dogecoin, such as an Antminer L7",
      },
    },
    copyThe: (label: string) => `Copy ${label}`,
    copied: "Copied",
    copy: "Copy",
    copyFailed: "Could not copy. Select the text and copy it by hand.",
    passwordAnything: "Anything works: the pool doesn't use it.",
    passwordAnythingParent: (coin: string) =>
      `Anything works: the pool doesn't use it. Where your test ${coin} is paid is set below, under "Get paid in Bitcoin and Litecoin".`,
    examplesSentence: (examples: string) => `${examples}.`,
    mergedWith: (coinLower: string, coin: string) =>
      `Mines Keystead and test ${coinLower} at the same time (${coin}'s test network), with no extra work for your machine.`,
    poolAddress: "Pool address",
    worker: "Worker",
    workerHint:
      "Your Keystead address, then a name for this machine. What it earns is paid to this address.",
    password: "Password",
    startingDifficulty: "Starting difficulty",
    startingDifficultyHint:
      "How hard each piece of work the pool hands out is. The pool adjusts it to your machine by itself, so leave your machine's own difficulty setting empty.",
    poolPower: "Pool power",
    detailsLabel: (title: string) => `${title}: details`,
    protocol: "Protocol: stratum v1, Bitcoin's form",
    litecoinUnits: " (Litecoin difficulty units)",
    lowestDifficulty: (d: string) => `Lowest difficulty: ${d}`,
    difficultyAim:
      "Difficulty aims at a share about every 12 seconds, changing at most 4× at a time",
    versionRolling: "Version rolling (ASICBoost): mask 1fffe000",
    extranonce: "Extranonce2: 4 bytes",
    mergedMining: "Merged mining: Keystead's block in the parent coinbase (chain ID 0x4B53)",
    title: "Have a mining machine (ASIC)?",
    intro: (pool: string) =>
      `A mining machine, called an ASIC, is a separate device built to do one kind of mining work very fast. ${pool} takes two kinds. This app doesn't run your machine: type these settings into the machine's own setup page, the one you open in a web browser.`,
    earnsWithParent:
      "On this test network your machine earns test coins with no value: Keystead, and test bitcoin or litecoin.",
    earnsKstdOnly:
      "On this test network your machine mines Keystead only, and earns test coins with no value.",
    earnsKstdOnlyMainnet: "Your machine mines Keystead only and is paid in KSTD.",
    machineName: "Machine name",
    machineNameHint:
      "Shown after your address, so you can tell machines apart. Letters, digits, - and _.",
    gettingAddress: "Getting your address…",
    getPaid: "Get paid in Bitcoin and Litecoin",
    linkLost: "The pool no longer has your link. Link your addresses again to be paid.",
    linkedNone: "Linked. The pool pays the test coins your machines earn to this wallet.",
    linkedLtc:
      "Linked. The pool pays the test coins your machines earn to this wallet: Litecoin to your Litecoin address.",
    linkedBtc:
      "Linked. The pool pays the test coins your machines earn to this wallet: Bitcoin to your Bitcoin address.",
    linkedBoth:
      "Linked. The pool pays the test coins your machines earn to this wallet: Litecoin to your Litecoin address, Bitcoin to your Bitcoin address.",
    notLinked:
      "Your machine earns test bitcoin or litecoin too. To be paid them, link this wallet's addresses to the pool. Until then the pool keeps them for you.",
    couldNotCheck: "Couldn't check the link with the pool just now.",
    btcTestnet4: "Bitcoin is paid on Bitcoin's testnet4, which this app doesn't show yet.",
    linkingExplained:
      "Linking signs a short message with your mining address, so only you can choose where the pool pays you. You see the exact words and approve them first. It can't move money. You need to have mined with this address first.",
    turnOnCoins: "Turn on Bitcoin or Litecoin in Settings, under Coins, to link it.",
    waitingApproval: "Waiting for your approval…",
    linkNew: "Link my new addresses",
    link: "Link my addresses",
    linked: "Linked.",
    heldTitle: "Held for you by the pool",
    heldIntro: "Not in your wallet yet: the pool holds it until it pays you. As the pool reports it.",
    maturing: (amount: string, coin: string) =>
      `${amount} ${coin} maturing: from blocks found recently, ready after 100 more blocks on that chain`,
    owed: (amount: string, coin: string) => `${amount} ${coin} waiting for the next payout`,
    inPayout: (amount: string, coin: string) => `${amount} ${coin} being paid to you now`,
    noAddress: (coin: string) =>
      `The pool has no ${coin} address for you yet. Link your addresses under "Have a mining machine (ASIC)?" so it can pay you.`,
    paidOnTestnet4: "Paid on Bitcoin's testnet4, which this app doesn't show yet.",
  },
  helperRun: {
    entryTitle: "Your helper node",
    entryPitch: "Have a computer that's always on? Run a helper node so other people can earn through you, and earn a fee on their rewards.",
    entryButton: "+ Run a helper node",
    entryLine: (n: number, status: string) =>
      `${n} stakes delegated · ${status}`,
    title: "Run a helper node",
    intro: "Vote on blocks for other stakers who hand their stakes to you, and earn a commission on their rewards, on top of your own stake's.",
    alwaysOn: (min: string) =>
      `This is always-on work. A helper only earns while its node is online and voting. You'll need a machine that stays on (this computer kept running, or a server) and a self-stake of at least ${min} KSTD.`,
    capNote: (cap: string, n: number) =>
      `No helper may hold more than about ${cap} KSTD of stake in all (the concentration cap, from the chain; ${n} helpers active now).`,
    notOpen: (block: number, when: string) =>
      `Helper nodes open at block ${block} (${when}). Until then nothing can be registered or run.`,
    nameLabel: "Name shown to delegators",
    nameHint: "A public label only: delegators judge a helper by its record on the chain, not its name.",
    commissionLabel: "Commission (%)",
    commissionHint: "Your choice, from 0% to 10% of each delegated vote's reward. You can change it later; a rise waits about a week.",
    payoutLabel: "Pay my commission to",
    payoutHint: "A fresh address of this wallet, kept for the commission so you can see what it earns. Never the helper's own key.",
    stakeLabel: "Self-stake (KSTD)",
    stakeHint: (min: string, have: string) =>
      `Locked as your helper's own stake: at least ${min} KSTD. You have ${have} KSTD to spend.`,
    whereLabel: "Where it runs",
    thisComputer: "On this computer",
    thisComputerNote: "Keystead runs the helper while the app is open and the wallet unlocked. While the app is closed, the helper doesn't vote and earns nothing.",
    server: "On a server",
    serverNote: "For 24/7 uptime. Keystead saves an encrypted key file for the server and shows the setup steps. The key is never shown or saved unencrypted.",
    passwordLabel: "Password for the key file",
    passwordHint: "At least 8 characters. The server needs it at each start; it isn't kept here.",
    passwordAgain: "Type the password again",
    passwordsDiffer: "The two passwords don't match.",
    unreachable: "Other nodes can't reach this computer, so a helper here would miss many of its votes and earn little. Fix it first in Settings, Connection, or run the helper on a server.",
    noFee: "No fee: your self-stake is the commitment that registers you.",
    step1: "1. Lock the self-stake",
    step2: "2. Register the helper",
    step2Wait: "Register once the self-stake is in a block (a minute or two).",
    reviewStake: (amount: string, fee: string) =>
      `Lock ${amount} KSTD as your helper's self-stake. Network fee: ${fee} KSTD. The coins stay in your wallet; only you can unstake them.`,
    reviewRegister: (name: string, commission: string, fee: string) =>
      `Register ${name} at ${commission}% commission. Network fee: ${fee} KSTD; no coins move otherwise.`,
    reviewUpdate: (commission: string, fee: string) =>
      `Change the commission to ${commission}%. Network fee: ${fee} KSTD.`,
    reviewRetire: (fee: string) =>
      `Retire your helper. Network fee: ${fee} KSTD.`,
    register: "Register helper",
    confirm: "Confirm",
    cancel: "Cancel",
    sent: "Sent. It counts once it's in a block.",
    startsWhen: "It becomes active at a daily checkpoint once the self-stake is a day old.",
    verified: "✓ verified on the chain",
    reported: "reported by your node",
    delegations: "Delegations received",
    delegationsValue: (n: number, amount: string) =>
      `${n} stakes · ${amount} KSTD`,
    votes: "Votes carried this epoch",
    votesValue: (carried: number, seats: number) =>
      `${carried} of ${seats}`,
    earned: "Commission earned",
    earnedOutside: "Paid to an address outside this wallet",
    capacity: "Capacity vs cap",
    capacityValue: (claimed: string, cap: string) =>
      `${claimed} of ${cap} KSTD`,
    uptime: "Running for",
    hadPeer: "Had a peer",
    reachableLabel: "Reachable from outside",
    yes: "Yes",
    no: "No",
    notKnown: "Not known yet",
    runningHere: "Helper running on this computer · keep the app open to keep voting",
    notRunningHere: "Not running on this computer right now: it runs while the app is open and the wallet unlocked, once registered.",
    onServer: "Runs on your server",
    serverSteps: "Setup on the server",
    status: (s: string) =>
      `${({ working: "Active", starting: "Starting", degraded: "Missed its votes last epoch", "not working": "Not working", retiring: "Retiring", staking: "Waiting for the self-stake", "key missing": "Key missing on this computer", "ready to register": "Ready to register" } as Record<string, string>)[s] ?? s}`,
    changeCommission: "Change commission",
    commissionNow: (p: string) =>
      `Commission now: ${p}%`,
    commissionPending: (p: string, block: number) =>
      `Changing to ${p}% from block ${block}`,
    commissionRule: "A cut applies at the next daily checkpoint. A rise waits at least 7 checkpoints (about a week), so delegators can leave first.",
    commissionFrom: (block: number) =>
      `This change applies from block ${block}.`,
    retire: "Retire helper",
    retireNote: "Delegated stakes go back to voting from their own wallets at the next checkpoint. Your self-stake stays staked until you unstake it.",
  },
};
