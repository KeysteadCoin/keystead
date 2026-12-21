// Draft translation (zh-CN), not yet checked by a native speaker.
import type { Messages } from "../en";
import { plural } from "../plural";

// Strings for screens/Bitcoin.tsx, Ethereum.tsx, Monero.tsx, Solana.tsx.
export const coins: Messages["coins"] = {
  // A coin's name in running text ("Receive bitcoin"); Latin script stays
  // undeclined in Russian.
  names: { bitcoin: "比特币", litecoin: "莱特币" },
  /** Words the coins' screens share. Coin names and tickers come in as arguments. */
  shared: {
    priceNotAvailable: "暂无价格",
    testCoins: "测试币，没有价值",
    /** `dollars` is already written out, "$3,000.00". */
    aboutDollars: (dollars: string) => `约 ${dollars}`,
    priceOutOfDate: "（价格已过时）",
    outOfDate: "（已过时）",
    perCoin: (price: string, ticker: string) => ` · 每 ${ticker} $${price}`,
    atBlock: (height: string) => ` · 区块 ${height}`,
    inYourWallet: "在你的钱包里（只有你的密钥能动用）",
    canBeSentNow: "现在可以发送。",
    /** `what` is an amount with its ticker, or several joined. */
    notSpendableYet: (what: string) => `暂不可用：${what}`,
    plusNotSpendableYet: (amount: string, ticker: string) => `另有 ${amount} ${ticker} 暂不可用`,
    open: (name: string) => `打开 ${name}`,
    receive: (what: string) => `收款 ${what}`,
    send: (what: string) => `发送 ${what}`,
    giveAddress: (what: string) =>
      `把这个地址给向你支付 ${what} 的人，或让对方扫码。`,
    qrLabel: (what: string) => `你的 ${what} 地址二维码`,
    yourAddress: (what: string) => `你的 ${what} 地址`,
    copyFailed: "无法复制。请选中地址后手动复制。",
    copied: "已复制",
    copyAddress: "复制地址",
    waitTitle: "这笔付款需等待 24 小时",
    waitBody:
      "向 {address} 发送 {amount} 是一笔大额付款，而且你以前没有向这个地址付过款。为了防止你被骗，这笔付款要在 24 小时后才能发送。在此之前不会签名，你也可以随时取消。",
    goBack: "返回",
    waitThenSend: "等待 24 小时后发送",
    checkBeforeSend: "发送前请核对",
    youAreSending:
      "你正在向 {address} 发送 {amount}。加上 {fee} 的网络手续费，共有 {total} 会从你的钱包转出。此操作无法撤销。",
    newRecipient:
      "你以前没有向这个地址发送过。请逐个字符核对：发到错误地址的钱无法找回。",
    approveInWindow: "请在弹出的窗口中确认…",
    sendNow: "立即发送",
    paymentsWaiting: (what: string) => `等待中的 ${what} 付款`,
    waitingItem: "{amount} 发往 {address}",
    readyToSend: " · 可以发送",
    canBeSentFrom: (when: string) => ` · ${when} 起可以发送`,
    reviewAndSend: "核对并发送",
    cancelThisPayment: "取消这笔付款",
    canSendUpTo: "你最多可以发送 {amount}",
    canSendUpToLessFee: "你最多可以发送 {amount}，需扣除网络手续费。",
    sentOnItsWay: (network: string) => `已发送，正在发往 ${network} 网络：{txid}`,
    /** `list` is the waiting list's heading, quoted. */
    scheduled: (amount: string, when: string, list: string) =>
      `已安排。${amount} 可在 ${when} 起发送，会显示在“${list}”下。`,
    theirAddress: (name: string) => `对方的 ${name} 地址`,
    amount: "金额",
    reviewSend: "核对发送",
    history: (name: string) => `${name} 记录`,
    noPayments: (what: string) => `还没有 ${what} 付款。`,
    sent: (amount: string, ticker: string) => `已发送 ${amount} ${ticker}`,
    received: (amount: string, ticker: string) => `已收到 ${amount} ${ticker}`,
    notInBlockYet: "尚未进入区块",
    confirming: (n: number, needed: number) => `确认中（${n}/${needed} 个区块）`,
    confirmed: (n: number) => plural("zh-CN", n, { other: `已确认（${n} 个区块）` }),
    speedUp: "加速",
  },
  /** Bitcoin, and Litecoin on the same screens: `lower` is the coin's name mid-sentence. */
  btc: {
    confirmWords: "比特币付款通常在一小时内确认。如果太慢，可以在记录中加速。",
    arriving: "正在到账，尚未进入区块",
    change: "你自己付款的找零，进入区块前",
    maturing: "挖矿奖励，成熟之前",
    leftToday: (left: string) => `今天你还可以发送约 $${left}（所有币种合计）。`,
    onlySendHere: (lower: string) => `这里只能接收 ${lower}。发到这里的其他币会丢失。`,
    /** The bold start of `highFee`. */
    highFeeStrong: (fee: string) => `网络手续费为 ${fee}`,
    highFee: "{fee}，超过你发送金额的十分之一。",
    highFeeHelp: "如果这不是你的本意，请返回并多发一些，或选择更低的手续费。",
    feeWholeNumber: (unit: string) => `请以 ${unit} 为单位输入整数手续费，或留空。`,
    feeRate: (unit: string) => `手续费率（${unit}）`,
    feeRateHint: "留空则使用网络当前费率。",
    waitingNote: (n: number, lower: string) =>
      plural("zh-CN", n, {
        other: `有 ${n} 笔 ${lower} 付款在等待：请查看“发送 ${lower}”。`,
      }),
    // NATIVE REVIEW before mainnet (BTC review): gettingReady, readyChecked, readyLeft, readyThen.
    gettingReady: (lower: string) => `正在为新钱包准备 ${lower}`,
    readyChecked: (checked: number, ofAbout: number) =>
      `已检查 ${checked.toLocaleString("zh-CN")} 个区块，共约 ${ofAbout.toLocaleString("zh-CN")} 个`,
    // NATIVE REVIEW before mainnet (LTC review M-4): restoringHistory.
    restoringHistory: (name: string, block: number, of: number) =>
      `正在恢复 ${name} 历史：第 ${block.toLocaleString("zh-CN")} 个区块，共 ${of.toLocaleString("zh-CN")} 个。可能需要一小时；完成后会显示余额。`,
    readyLeft: (secs: number) => {
      if (secs < 60) return "剩余不到一分钟";
      const min = Math.round(secs / 60);
      if (min < 90) return `大约还需 ${min} 分钟`;
      return `大约还需 ${Math.round(min / 60)} 小时`;
    },
    readyThen: "完成后，你的地址会显示在这里。你可以离开此页面，准备会继续进行。",
  },
  ltc: {
    confirmWords: "莱特币付款通常在几分钟内确认。",
  },
  eth: {
    usdcOnEthereum: "以太坊上的 USDC",
    giveAddress: "把这个地址给向你付款的人，或让对方扫码。",
    receiveNoteUsdc:
      "USD Coin 运行在以太坊上：这个地址和你的 ETH 地址相同。目前这里只能接收以太坊测试网络（Sepolia）上的 ETH 和 USDC。发到这里的其他币会丢失。这也是 MetaMask 用你的助记词显示的同一个地址。",
    receiveNoteEth:
      "你的 USDC 也使用这个地址。目前这里只能接收以太坊测试网络（Sepolia）上的 ETH 和 USDC。发到这里的其他币会丢失。这也是 MetaMask 用你的助记词显示的同一个地址。",
    usdcFreeze: "USDC 的发行方 Circle 可以冻结任何地址里的 USDC。",
    youAreSendingEth:
      "你正在向 {address} 发送 {amount}。加上最多 {fee} 的网络手续费，最多会有 {total} 从你的钱包转出。此操作无法撤销。",
    youAreSendingUsdc:
      "你正在向 {address} 发送 {amount}，网络手续费最多 {fee}。此操作无法撤销。",
    usdcFeeInEth: "USD Coin 运行在以太坊上，所以手续费用少量 ETH 支付。",
    timing:
      "通常一分钟内进入区块；以太坊让它最终确认后（约 13 分钟后），收款人就可以使用。实际收取的手续费通常低于显示的最高值。",
    highFee: "网络手续费可能超过你发送金额的十分之一。",
    paymentsWaiting: "等待中的 ETH 和 USDC 付款",
    canSendUpToUsdc: "你最多可以发送 {amount}。手续费用 ETH 支付。",
    networkFee: "网络手续费",
    speedLow: "低（手续费上涨时可能要等）",
    speedMedium: "中",
    speedHigh: "高（最快）",
    cancelTitle: "取消这笔付款？",
    speedUpTitle: "加速这笔付款？",
    cancelExplain:
      "钱包会改为以更高的手续费向自己支付 0。如果取消先进入区块，原付款就不会发生；如果原付款先进入区块，取消就不起作用。",
    speedUpExplain: "用更高的手续费重新发送同一笔付款，让它更快进入区块。",
    newFee: (extra: string) =>
      `新的网络手续费：最多 {fee}（多出的 ${extra} ETH 计入今天的限额）。`,
    cancelThePayment: "取消付款",
    speedItUp: "加速",
    onTheirWay: "发送中",
    sentToNetwork: "已发送到以太坊网络：{txid}",
    cancelling: (what: string) => `正在取消：${what}`,
    signedAgo: (minutes: number, fee: string) =>
      plural("zh-CN", minutes, {
        other: `· ${minutes} 分钟前签名 · 手续费最多 ${fee} ETH`,
      }),
    speedUpCancel: "加速取消",
    cancelPayment: "取消付款",
    useHigherFee: "仍使用更高的手续费",
    toAddress: " 发往 {address}",
    fromAddress: " 来自 {address}",
    derived: " · 根据你的余额推算，不显示发送方",
    fee: (fee: string) => `· 手续费 ${fee} ETH`,
    feeUpTo: (fee: string) => `· 手续费最多 ${fee} ETH`,
    aboutTime: (when: string) => `· 约 ${when}`,
    ethereumBlock: (block: number) => ` · 以太坊区块 ${block}`,
    stillChecking: "你的部分 ETH 和 USDC 付款仍在核查中，核查完成后会显示在这里。",
    noPayments: "还没有 ETH 或 USDC 付款。",
    /** Joins "0.1 ETH" and "5 USDC". */
    and: " 和 ",
    confirmingNote: "已收到；以太坊让它最终确认后即可使用，约需 13 分钟。",
    receiveButton: "收款",
  },
  xmr: {
    stillLooking: "仍在查找你的 XMR",
    receiveNote:
      "目前这里只能接收门罗币测试网络（stagenet）上的 XMR。发到这里的其他币会丢失。每次收款你都会得到一个新地址，付款人无法把你的各笔付款关联起来；这些地址都属于你的同一组助记词，Cake Wallet 也能找到它们。",
    receiveSpendNote:
      "收到的钱在 10 个区块后（约 20 分钟）可以使用。门罗币会隐藏金额和付款双方，所以只有这个钱包能看出这笔钱是你的。",
    newAddress: "新地址",
    mainAddress: "主地址（用于导出；收款最好使用新地址）：{address}",
    yourMainAddress: "你的 XMR 主地址",
    youAreSending:
      "你正在向 {address} 发送 {amount}。加上最多 {fee} 的网络手续费（通常远低于此），最多会有 {total} 从你的钱包转出。此操作无法撤销。",
    timing:
      "对方钱包在 10 个区块后（约 20 分钟）可以使用这笔钱。在你的付款进入区块前，它用到的币不算作你可用的钱。",
    handedToNodes: "已交给门罗币节点。进入区块后（几分钟内）才算发送成功：{txid}",
    /** Advanced mode's fee priority for a payment (monerod's first three). */
    priorityLegend: "希望多快到账？",
    priorityLow: "较慢，最便宜",
    priorityNormal: "普通",
    priorityElevated: "较快（手续费更高）",
    priorityHint:
      "Monero 网络繁忙时，较高的手续费能让付款更快进入区块。每个选项的最高费用都相同。",
    /** The priority chosen, restated on the review (Advanced mode). */
    priorityChosen: "手续费速度：{speed}",
    /** Faster's rate was above the wallet's most per unit of weight (XMR review #7). */
    feeCapped:
      "Monero 网络当前“较快”的手续费高于本钱包愿付的上限，因此这笔付款按上限支付，可能比平时的“较快”更慢到账。",
    tryAgainNow: "现在可以重新尝试这笔付款。",
    /** The bold start of `ringExplain`. */
    ringFailed: "上次有一笔付款没能完成。",
    ringExplain:
      "{failed}为了保护你的付款隐私，门罗币会把每笔付款与链上其他付款混在一起。重试会让门罗币节点多知道一点哪些币是你的，所以它会等你决定。如果失败是因为节点没有响应，最好先等一会儿。",
    tryAgain: "重试",
    chooseMonth: "请选择年份和月份。",
    findTitle: "查找你的 XMR",
    findIntro: "门罗币会隐藏谁拥有什么，所以这个钱包要自己在链上查找属于你的钱。它需要知道从哪里开始。",
    usedElsewhere: "你是否在其他钱包（例如 Cake Wallet）里用过这组助记词？",
    usedYes: "用过，或者我不确定",
    usedNo: "没有，只在 Keystead 里用过",
    searchAllNote:
      "钱包会搜索整条链。这很慢：可能要好几个小时，而且应用需要一直开着。期间你可以使用钱包的其他功能。",
    searchEverything: "全部搜索",
    whenMade: "你大约是什么时候创建这个钱包的？",
    whenMadeNote: "会从那之前一周开始查找。如果不确定，就选一个更早的月份：只是会多花些时间。",
    startLooking: "开始查找",
    heavyBlock: (height: number) =>
      `门罗币区块 ${height} 数据量太大，无法快速查完，为了让电脑保持流畅，钱包在这里暂停了。继续处理可能会让电脑忙碌一段时间。`,
    letThrough: "继续处理",
    aboutMinutes: (n: number) => plural("zh-CN", n, { other: `约 ${n} 分钟` }),
    aboutHours: (n: number) => plural("zh-CN", n, { other: `约 ${n} 小时` }),
    /** `time` is `aboutMinutes` or `aboutHours`. */
    confirmingIncoming: (n: number, needed: number, time: string) =>
      `暂不可用：确认中，${n}/${needed} 个区块（还需${time}）`,
    lockedUntilBlock: (block: string) => `暂不可用：发送方将它锁定到区块 ${block}`,
    lockedUntilTime: (time: string) => `暂不可用：发送方将它锁定到 ${time}`,
    locked: "暂不可用：发送方锁定了它",
    stillLookingHistory: "仍在查找门罗币链：部分付款可能还没显示。",
    miningReward: (amount: string) => `挖矿奖励 ${amount} XMR`,
    sendingAtMost: (amount: string) => `正在发送最多 ${amount} XMR`,
    networkFee: (fee: string) => ` · 网络手续费 ${fee} XMR`,
    feeIncluded: " · 已含网络手续费",
    someChange: " · 部分会作为找零退回",
    lockedNote: "门罗币到账 10 个区块后（约 20 分钟）可以使用（挖矿奖励需 60 个区块，约 2 小时）。",
    onTheirWay: (n: number) =>
      plural("zh-CN", n, {
        other: `有 ${n} 笔付款正在发送。在进入区块之前，钱包每 2 分钟会把它重新交给门罗币节点。`,
      }),
    lookingFrom: (block: string) => ` · 从区块 ${block} 开始查找`,
    screenNote: "这台电脑无法阻止截取此屏幕。请确保没有人能看到它，也不要共享屏幕。",
    exportTitle: "导出门罗币密钥",
    exportIntro:
      "用于在其他门罗币钱包中使用这个钱包的 XMR。你的助记词已经包含它：只有在某个钱包无法使用 Keystead 的助记词时才需要这个。",
    whatToShow: "要显示的内容",
    viewOnly: "仅查看：让其他钱包能看到这些 XMR，但不能花",
    everything: "全部：25 个词的门罗币种子和花费密钥，可以花掉这些 XMR",
    /** The bold start of `fullWarning`. */
    fullWarningStrong: "这 25 个词和花费密钥可以花掉这里所有的 XMR。",
    fullWarning: "{strong}任何看到它们的人都能拿走。你的助记词还能控制这个钱包里的其他所有币。",
    understood: "我明白，并且没有人能看到我的屏幕",
    walletPassword: "你的钱包密码",
    cancel: "取消",
    checking: "正在检查…",
    show: "显示",
    yourKeys: "你的门罗币密钥",
    yourViewOnly: "你的门罗币仅查看导出",
    network: "网络",
    mainAddressLabel: "主地址",
    restoreHeight: "恢复高度",
    restoreHeightUnknown: "未知：从链的开头恢复（较慢）",
    privateViewKey: "私有查看密钥",
    privateSpendKey: "私有花费密钥",
    seedTitle: "25 个词的门罗币种子",
    restoreHelp:
      "在 Monero GUI、Feather、Cake Wallet 或 Monerujo 中，选择用 25 个词的种子恢复，并填入上面的恢复高度。",
    writeDown: "如有需要，请手抄下来。这里无法复制。",
    savedTo:
      "已加密保存到 {path}。Keystead 的恢复工具（kstd-xmr-recover --open）可以用文件密码打开它。",
    choosePassword:
      "为文件设置一个密码。没有密码，任何人都打不开这个文件，包括你自己。不要把文件放在会同步到云端的文件夹里。它绝不会覆盖已有的文件。",
    filePassword: "文件密码（至少 8 个字符）",
    filePasswordAgain: "再次输入文件密码",
    chooseWhere: "选择保存位置",
    saveAnyway: "仍然保存到那里",
    saveEncrypted: "加密保存…",
    doneHide: "完成，隐藏",
    filePasswordsDiffer: "两次输入的文件密码不一致。",
  },
  sol: {
    keptForRent: (amount: string) => `另有 ${amount} SOL 留作租金`,
    receiveNote:
      "目前这里只能接收 Solana 测试网络（devnet）上的 SOL。发到这里的其他币会丢失。这也是 Phantom 和 Solflare 用你的助记词显示的同一个地址。",
    timing: "SOL 付款通常在一分钟内到账。",
    highFee: "网络手续费超过你发送金额的十分之一。",
    stillChecking: "你的部分 SOL 付款仍在核查中，核查完成后会显示在这里。",
    failed: (amount: string) => `失败的 Solana 付款：手续费 ${amount} SOL`,
    /** `sign` is "−" or "+". */
    other: (sign: string, amount: string) => `其他 Solana 活动：${sign}${amount} SOL`,
    refused: "被网络拒绝",
    confirmed: "已确认",
    rentNote: "Solana 要求每个使用中的账户保留这么多（最低租金），所以钱包把它留在那里。",
  },
};
