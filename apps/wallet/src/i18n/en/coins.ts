import { plural } from "../plural";

// Strings for screens/Bitcoin.tsx, Ethereum.tsx, Monero.tsx, Solana.tsx.
export const coins = {
  // A coin's name in running text ("Receive bitcoin"); Latin script stays
  // undeclined in Russian.
  names: { bitcoin: "bitcoin", litecoin: "litecoin" },
  /** Words the coins' screens share. Coin names and tickers come in as arguments. */
  shared: {
    priceNotAvailable: "price not available yet",
    /** In place of a dollar value on a test network: its coins are worth nothing. */
    testCoins: "test coins, no value",
    /** `dollars` is already written out, "$3,000.00". */
    aboutDollars: (dollars: string) => `about ${dollars}`,
    priceOutOfDate: " (price out of date)",
    outOfDate: " (out of date)",
    perCoin: (price: string, ticker: string) => ` · $${price} per ${ticker}`,
    atBlock: (height: string) => ` · block ${height}`,
    inYourWallet: "In your wallet (only your keys can move it)",
    canBeSentNow: "Can be sent now.",
    /** `what` is an amount with its ticker, or several joined. */
    notSpendableYet: (what: string) => `Not spendable yet: ${what}`,
    plusNotSpendableYet: (amount: string, ticker: string) => `+${amount} ${ticker} not spendable yet`,
    open: (name: string) => `Open ${name}`,
    receive: (what: string) => `Receive ${what}`,
    send: (what: string) => `Send ${what}`,
    giveAddress: (what: string) =>
      `Give this address to whoever is paying you in ${what}, or let them scan the code.`,
    qrLabel: (what: string) => `QR code of your ${what} address`,
    yourAddress: (what: string) => `Your ${what} address`,
    copyFailed: "Could not copy. Select the address and copy it by hand.",
    copied: "Copied",
    copyAddress: "Copy address",
    waitTitle: "This payment waits 24 hours",
    waitBody:
      "{amount} to {address} is a large payment to an address you have not paid before. To protect you from scams, it can be sent 24 hours from now. Nothing is signed until then, and you can cancel it at any time.",
    goBack: "Go back",
    waitThenSend: "Wait 24 hours, then send",
    checkBeforeSend: "Check before you send",
    youAreSending:
      "You are sending {amount} to {address}. With the network fee of {fee}, {total} will leave your wallet. This cannot be undone.",
    newRecipient:
      "You have not sent to this address before. Check every character: money sent to a wrong address cannot be recovered.",
    approveInWindow: "Approve it in the window that opened…",
    sendNow: "Send now",
    paymentsWaiting: (what: string) => `${what} payments waiting`,
    waitingItem: "{amount} to {address}",
    readyToSend: " · ready to send",
    canBeSentFrom: (when: string) => ` · can be sent from ${when}`,
    reviewAndSend: "Review and send",
    cancelThisPayment: "Cancel this payment",
    canSendUpTo: "You can send up to {amount}",
    canSendUpToLessFee: "You can send up to {amount}, less the network fee.",
    sentOnItsWay: (network: string) => `Sent. It is on its way to the ${network} network: {txid}`,
    /** `list` is the waiting list's heading, quoted. */
    scheduled: (amount: string, when: string, list: string) =>
      `Scheduled. ${amount} can be sent from ${when}; it will be under "${list}".`,
    theirAddress: (name: string) => `Their ${name} address`,
    amount: "Amount",
    reviewSend: "Review send",
    history: (name: string) => `${name} history`,
    noPayments: (what: string) => `No ${what} payments yet.`,
    sent: (amount: string, ticker: string) => `Sent ${amount} ${ticker}`,
    received: (amount: string, ticker: string) => `Received ${amount} ${ticker}`,
    notInBlockYet: "Not in a block yet",
    confirming: (n: number, needed: number) => `Confirming (${n} of ${needed} blocks)`,
    confirmed: (n: number) =>
      plural("en", n, { one: `Confirmed (${n} block)`, other: `Confirmed (${n} blocks)` }),
    speedUp: "Speed up",
  },
  /** Bitcoin, and Litecoin on the same screens: `lower` is the coin's name mid-sentence. */
  btc: {
    confirmWords:
      "Bitcoin payments usually confirm within an hour. If it is slow, you can speed it up from History.",
    arriving: "arriving, not in a block yet",
    change: "change from your own payment, until it is in a block",
    maturing: "mining rewards, until they mature",
    leftToday: (left: string) => `You can still send about $${left} today (all coins together).`,
    onlySendHere: (lower: string) => `Only send ${lower} here. Other coins sent to it are lost.`,
    /** The bold start of `highFee`. */
    highFeeStrong: (fee: string) => `The network fee is ${fee}`,
    highFee: "{fee}, more than a tenth of what you are sending.",
    highFeeHelp: "If that is not what you meant, go back and send more, or choose a lower fee.",
    feeWholeNumber: (unit: string) => `Enter the fee as a whole number of ${unit}, or leave it empty.`,
    feeRate: (unit: string) => `Fee rate (${unit})`,
    feeRateHint: "Leave empty to use the network's current rate.",
    waitingNote: (n: number, lower: string) =>
      plural("en", n, {
        one: `A ${lower} payment is waiting: see Send ${lower}.`,
        other: `${n} ${lower} payments are waiting: see Send ${lower}.`,
      }),
    /** A new wallet's first sync, shown on Receive in place of the address (a normal wait). */
    gettingReady: (lower: string) => `Getting ${lower} ready for your new wallet`,
    readyChecked: (checked: number, ofAbout: number) =>
      `Checked ${checked.toLocaleString("en")} of about ${ofAbout.toLocaleString("en")} blocks`,
    /** A restore checking the coin's history from an older checkpoint (Litecoin's, from SegWit): it can take an hour. */
    restoringHistory: (name: string, block: number, of: number) =>
      `Restoring ${name} history: block ${block.toLocaleString("en")} of ${of.toLocaleString("en")}. This can take an hour; your balance shows when it is done.`,
    readyLeft: (secs: number) => {
      if (secs < 60) return "Less than a minute left";
      const min = Math.round(secs / 60);
      if (min < 90) return plural("en", min, { one: "About a minute left", other: `About ${min} minutes left` });
      const h = Math.round(min / 60);
      return plural("en", h, { one: "About an hour left", other: `About ${h} hours left` });
    },
    readyThen: "Your address appears here when it is done. You can leave this screen: it carries on.",
  },
  ltc: {
    confirmWords: "Litecoin payments usually confirm within a few minutes.",
  },
  eth: {
    usdcOnEthereum: "USDC on Ethereum",
    giveAddress: "Give this address to whoever is paying you, or let them scan the code.",
    receiveNoteUsdc:
      "USD Coin runs on Ethereum: this is the same address as your ETH. Only send ETH and USDC here, on Ethereum's test network (Sepolia) for now. Other coins sent to it are lost. It is the same address MetaMask shows for your recovery phrase.",
    receiveNoteEth:
      "Your USDC uses this same address. Only send ETH and USDC here, on Ethereum's test network (Sepolia) for now. Other coins sent to it are lost. It is the same address MetaMask shows for your recovery phrase.",
    usdcFreeze: "USDC's issuer, Circle, can freeze the USDC in any address.",
    youAreSendingEth:
      "You are sending {amount} to {address}. With a network fee of at most {fee}, at most {total} will leave your wallet. This cannot be undone.",
    youAreSendingUsdc:
      "You are sending {amount} to {address}, with a network fee of at most {fee}. This cannot be undone.",
    usdcFeeInEth: "USD Coin runs on Ethereum, so the fee is paid in a little ETH.",
    timing:
      "Usually in a block within a minute; it can be spent by the person you pay once Ethereum makes it final, about 13 minutes later. The fee charged is usually less than the most shown.",
    highFee: "The network fee could be more than a tenth of what you are sending.",
    paymentsWaiting: "ETH and USDC payments waiting",
    canSendUpToUsdc: "You can send up to {amount}. The fee is paid in ETH.",
    networkFee: "Network fee",
    speedLow: "Low (may wait if fees rise)",
    speedMedium: "Medium",
    speedHigh: "High (fastest)",
    cancelTitle: "Cancel this payment?",
    speedUpTitle: "Speed up this payment?",
    cancelExplain:
      "In its place, this wallet pays itself nothing, at a higher fee. If the cancel gets into a block first, the payment never happens; if the payment gets there first, the cancel does nothing.",
    speedUpExplain: "The same payment is sent again with a higher fee, so it gets into a block sooner.",
    newFee: (extra: string) =>
      `New network fee: at most {fee} (${extra} ETH more counts against today's limit).`,
    cancelThePayment: "Cancel the payment",
    speedItUp: "Speed it up",
    onTheirWay: "On their way",
    sentToNetwork: "Sent to the Ethereum network: {txid}",
    cancelling: (what: string) => `Cancelling: ${what}`,
    signedAgo: (minutes: number, fee: string) =>
      plural("en", minutes, {
        one: `· signed ${minutes} minute ago · fee at most ${fee} ETH`,
        other: `· signed ${minutes} minutes ago · fee at most ${fee} ETH`,
      }),
    speedUpCancel: "Speed up the cancel",
    cancelPayment: "Cancel payment",
    useHigherFee: "Use the higher fee anyway",
    toAddress: " to {address}",
    fromAddress: " from {address}",
    derived: " · worked out from your balance; the sender isn't shown",
    fee: (fee: string) => `· fee ${fee} ETH`,
    feeUpTo: (fee: string) => `· fee up to ${fee} ETH`,
    aboutTime: (when: string) => `· about ${when}`,
    ethereumBlock: (block: number) => ` · Ethereum block ${block}`,
    stillChecking:
      "Some of your ETH and USDC payments are still being checked and will appear here once they are.",
    noPayments: "No ETH or USDC payments yet.",
    /** Joins "0.1 ETH" and "5 USDC". */
    and: " and ",
    confirmingNote: "Received; it can be spent once Ethereum makes it final, in about 13 minutes.",
    receiveButton: "Receive",
  },
  xmr: {
    stillLooking: "Still looking for your XMR",
    receiveNote:
      "Only send XMR here, on Monero's test network (stagenet) for now. Other coins sent to it are lost. Each time you receive, you get a new address, so payers can't link your payments; all of them belong to your one recovery phrase, and Cake Wallet finds them too.",
    receiveSpendNote:
      "Money you receive can be spent after 10 blocks, about 20 minutes. Monero hides amounts and who paid whom, so only this wallet can see that the money is yours.",
    newAddress: "New address",
    mainAddress:
      "Main address (shown in exports; payments are better received at a new address): {address}",
    yourMainAddress: "Your main XMR address",
    youAreSending:
      "You are sending {amount} to {address}. With the network fee of at most {fee} (usually far less), at most {total} will leave your wallet. This cannot be undone.",
    timing:
      "The other wallet can spend it after 10 blocks, about 20 minutes. Until your payment is in a block, the coins it uses aren't counted as yours to spend.",
    handedToNodes:
      "Handed to Monero nodes. It counts as sent once it is in a block, in a few minutes: {txid}",
    /** Advanced mode's fee priority for a payment (monerod's first three). */
    priorityLegend: "How fast should it go?",
    priorityLow: "Slow and cheapest",
    priorityNormal: "Normal",
    priorityElevated: "Faster (higher fee)",
    priorityHint:
      "A higher fee gets the payment into a block sooner when Monero is busy. The most it can cost is the same at each.",
    /** The priority chosen, restated on the review (Advanced mode). */
    priorityChosen: "Fee speed: {speed}",
    /** Faster's rate was above the wallet's most per unit of weight (XMR review #7). */
    feeCapped:
      "Monero's network fee for Faster is above the most this wallet pays right now, so this payment pays that most and may take longer than Faster usually does.",
    tryAgainNow: "You can try the payment again now.",
    /** The bold start of `ringExplain`. */
    ringFailed: "A payment couldn't be made last time.",
    ringExplain:
      "{failed} To keep your payments private, Monero mixes each one with others from the chain. Trying again shows the Monero nodes a little more about which coins are yours, so it waits for you. If it failed because nodes didn't answer, waiting a while first is better.",
    tryAgain: "Try again",
    chooseMonth: "Choose a month and year.",
    findTitle: "Find your XMR",
    findIntro:
      "Monero hides who owns what, so this wallet looks through the chain itself for money that is yours. It needs to know where to start.",
    usedElsewhere: "Have you used these words in another wallet, such as Cake Wallet?",
    usedYes: "Yes, or I'm not sure",
    usedNo: "No, only in Keystead",
    searchAllNote:
      "The wallet searches the whole chain. It is slow: it can take many hours, and the app needs to stay open. You can use the rest of the wallet meanwhile.",
    searchEverything: "Search everything",
    whenMade: "About when did you make this wallet?",
    whenMadeNote:
      "It starts a week before then. If you're not sure, choose an earlier month: it only takes longer.",
    startLooking: "Start looking",
    heavyBlock: (height: number) =>
      `Monero block ${height} is too heavy to look through quickly, so the wallet stopped there to keep this computer responsive. Letting it through may keep the computer busy for a while.`,
    letThrough: "Let it through",
    aboutMinutes: (n: number) => plural("en", n, { one: `about ${n} minute`, other: `about ${n} minutes` }),
    aboutHours: (n: number) => plural("en", n, { one: `about ${n} hour`, other: `about ${n} hours` }),
    /** `time` is `aboutMinutes` or `aboutHours`. */
    confirmingIncoming: (n: number, needed: number, time: string) =>
      `Not spendable yet: confirming, ${n} of ${needed} blocks (${time} more)`,
    lockedUntilBlock: (block: string) => `Not spendable yet: its sender locked it until block ${block}`,
    lockedUntilTime: (time: string) => `Not spendable yet: its sender locked it until ${time}`,
    locked: "Not spendable yet: its sender locked it",
    stillLookingHistory: "Still looking through the Monero chain: some payments may be missing.",
    miningReward: (amount: string) => `Mining reward ${amount} XMR`,
    sendingAtMost: (amount: string) => `Sending at most ${amount} XMR`,
    networkFee: (fee: string) => ` · network fee ${fee} XMR`,
    feeIncluded: " · network fee included",
    someChange: " · some comes back as change",
    lockedNote:
      "Monero money can be spent 10 blocks after it arrives, about 20 minutes (mining rewards after 60 blocks, about 2 hours).",
    onTheirWay: (n: number) =>
      plural("en", n, {
        one: `${n} payment is on its way. The wallet hands it to Monero nodes again every 2 minutes until it is in a block.`,
        other: `${n} payments are on their way. The wallet hands it to Monero nodes again every 2 minutes until it is in a block.`,
      }),
    lookingFrom: (block: string) => ` · looking from block ${block}`,
    screenNote:
      "This computer can't stop screenshots of this screen. Make sure nobody can see it, and don't share your screen.",
    exportTitle: "Export Monero keys",
    exportIntro:
      "For using this wallet's XMR in another Monero wallet. Your recovery phrase already covers it: you only need this for a wallet that can't take Keystead's words.",
    whatToShow: "What to show",
    viewOnly: "View-only: lets another wallet see this XMR, but not spend it",
    everything: "Everything: the 25-word Monero seed and the spend key, which can spend it",
    /** The bold start of `fullWarning`. */
    fullWarningStrong: "The 25 words and the spend key can spend all of this XMR.",
    fullWarning:
      "{strong} Anyone who sees them can take it. Your recovery phrase also covers every other coin in this wallet.",
    understood: "I understand, and nobody can see my screen",
    walletPassword: "Your wallet password",
    cancel: "Cancel",
    checking: "Checking…",
    show: "Show",
    yourKeys: "Your Monero keys",
    yourViewOnly: "Your view-only Monero export",
    network: "Network",
    mainAddressLabel: "Main address",
    restoreHeight: "Restore height",
    restoreHeightUnknown: "Not known: restore from the beginning of the chain (slower)",
    privateViewKey: "Private view key",
    privateSpendKey: "Private spend key",
    seedTitle: "25-word Monero seed",
    restoreHelp:
      "In Monero GUI, Feather, Cake Wallet or Monerujo, choose to restore from a 25-word seed and give the restore height above.",
    writeDown: "Write these down by hand if you need them. They can't be copied from here.",
    savedTo:
      "Saved, encrypted, to {path}. Keystead's recovery tool (kstd-xmr-recover --open) opens it with the file's password.",
    choosePassword:
      "Choose a password for the file. Without it, nobody can open the file, you included. Keep the file off folders that sync to the cloud. It never replaces a file already there.",
    filePassword: "File password (at least 8 characters)",
    filePasswordAgain: "The file password again",
    chooseWhere: "Choose where to save",
    saveAnyway: "Save there anyway",
    saveEncrypted: "Save encrypted…",
    doneHide: "Done, hide them",
    filePasswordsDiffer: "The two file passwords don't match.",
  },
  sol: {
    keptForRent: (amount: string) => `+${amount} SOL kept for rent`,
    receiveNote:
      "Only send SOL here, on Solana's test network (devnet) for now. Other coins sent to it are lost. This is the same address Phantom and Solflare show for your recovery phrase.",
    timing: "SOL payments usually arrive within a minute.",
    highFee: "The network fee is more than a tenth of what you are sending.",
    stillChecking: "Some of your SOL payments are still being checked and will appear here once they are.",
    failed: (amount: string) => `Failed Solana payment: ${amount} SOL fee`,
    /** `sign` is "−" or "+". */
    other: (sign: string, amount: string) => `Other Solana activity: ${sign}${amount} SOL`,
    refused: "Refused by the network",
    confirmed: "Confirmed",
    rentNote:
      "Solana requires every account in use to hold this much (its rent minimum), so this wallet keeps it there.",
  },
};
