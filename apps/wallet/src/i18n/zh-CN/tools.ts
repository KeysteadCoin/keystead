// Draft translation (zh-CN), not yet checked by a native speaker.
import type { Messages } from "../en";
// Strings for screens/Node.tsx, Updates.tsx, Details.tsx, Connection.tsx, AddressBook.tsx, SendChoices.tsx, SignMessage.tsx, ScanQr.tsx, RawTransaction.tsx, Notices.tsx.
import { plural } from "../plural";

export const tools: Messages["tools"] = {
  node: {
    copyLogFailed: "无法复制。请选中日志后手动复制。",
    keyTrusted: "{address}：它的新密钥已被信任；从下次同步起会重新使用它。",
    keyChanged:
      "{address} 显示的密钥和以前不同，所以不再使用它。可能有人插在你和它之间。如果它的运营者告诉你密钥已更换，请把它和对方念给你的密钥核对一致后，再信任它。",
    keyShowsNow: "它现在显示的密钥：",
    keyShowsNowLabel: (address: string) => `${address} 现在显示的密钥`,
    trustNewKey: "信任它的新密钥",
    /** What the user types to approve a deep reorganisation. */
    approveWords: "跟随另一条分支",
    approved: (height: number) =>
      `已批准。如果另一条分支仍然到达区块 ${height}，钱包会在下次同步时跟随它。`,
    approveOtherBranch: "批准另一条分支",
    splitAlert: (forkHeight: number, tipHeight: number, reason: string) =>
      `网络在区块 ${forkHeight} 处分叉了。另一条分支现在已到区块 ${tipHeight}，背后的挖矿工作量更多，但${reason}。这超出了本应用在不询问你的情况下会跟随的范围。`,
    reasonTooDeep: (blocks: number) => `跟随它会撤销此钱包所跟随的最近 ${blocks} 个区块`,
    reasonTooFar: (blocks: number) =>
      `它已超出分叉点 ${blocks} 个区块，太远了，本应用无法检查在它上面创建的质押`,
    attackerWarning:
      "控制你所用节点的攻击者可以向你展示这样一条分支。只有在你确定网络真的转到了这条分支时才批准，例如通过 Keystead 项目的公告或你自己的全节点得知。如果不确定，请不要批准：更新应用，或切换到全节点模式。",
    splitAt: (hash: string) => `分叉点：${hash}`,
    otherBranchAt: (hash: string) => `另一条分支当前位于：${hash}`,
    approveHint:
      "分叉区块保持不变；另一条分支的最新区块会随着它的增长而变化。批准的范围是该分支直到所显示的区块。",
    typeToApprove: "要批准，请输入 {words}",
    approve: "批准",
    typeTheWords: "请输入这些字来批准。",
    checkedHere: "在本机检查",
    whatThisAppChecks: "本应用检查的内容",
    checksVerified: "钱包所跟随的每个区块上的挖矿工作量和质押者的投票",
    checksWorkOnly: (from: number | null) =>
      `挖矿工作量和质押者的投票，但从区块 ${from} 起，这些区块只算作有挖矿支撑：应用关闭了很长时间，那些质押者之后可能已经卖掉了他们的密钥，而且不同网络上一致的节点太少。应用更新后会覆盖这些区块。`,
    checkingStartedAt: "检查起点",
    firstBlock: "第一个区块",
    startedFrom: (block: number | null) => `区块 ${block}，此版本应用自带的检查点`,
    otherBranches: "其他分支",
    noHeavierBranch: "没有挖矿工作量更多的分支",
    heavierPending: (height: number | null) =>
      `一条工作量更大的分支正在等待检查（最高到区块 ${height}）。在此期间，钱包停留在它已检查过的分支上。`,
    needsApproval: "一次深度分叉正在等待你的批准（见下方）。",
    updateNeeded: "需要更新",
    upgradeFrom: (block: number) =>
      `从区块 ${block} 起，质押者记录与此版本计算出的结果不符，而所有证明都齐全。网络可能在使用此版本不认识的规则。钱包停留在它能检查的最后一个区块。`,
    appVersion: "应用版本",
    checkpointOutdated: "它的检查点已超过 90 天。请更新应用，以便继续检查你的余额。",
    heading: "节点",
    network: "网络",
    mode: "模式",
    modeLight: "轻量：来自你的节点的区块头、区块过滤器和质押者投票，在本机检查",
    modeFull: "全节点：每个区块都在这台电脑上下载并检查",
    ownKey: "本节点的密钥",
    bestBlock: "最佳区块",
    bestBlockAt: (height: number, time: string) => `${height}，时间 ${time}`,
    bestBlockHash: "最佳区块哈希",
    walletCheckedUpTo: "钱包已检查到",
    walletHeight: (height: number) => `区块 ${height}`,
    waitingTransactions: "等待进入区块的交易（本节点所见）",
    maybeCancelled: "可能已被质押者取消的区块",
    none: "无",
    uncertainBlocks: (n: number) =>
      `${n}：早于本应用的检查点，因此按你的大多数节点所说来判断，没有在本机检查`,
    paymentsOnTheirWay: "正在到账的付款",
    queueIncomplete: "某个节点的待处理付款列表被截断了，所以发给你的付款可能要等进入区块后才会显示。",
    lastSyncWithNews: "最近一次有新内容的同步",
    lastSync: (time: string, height: number, checked: number, downloaded: number, undone: number) =>
      `${time}：同步到区块 ${height}，检查了 ${checked} 个区块过滤器，下载了 ${downloaded} 个区块${undone > 0 ? `，在一次重组中撤销了 ${undone} 个` : ""}`,
    nothingNew: "自打开钱包以来没有新内容。",
    lastSyncProblem: "最近一次同步问题",
    nodesInUseCount: (n: number) => `正在使用的节点（${n}）`,
    peersCount: (n: number) => `对等节点（${n}）`,
    bannedNodes: "因发送未通过检查的数据而暂停使用一小时：{nodes}",
    encryptionLight:
      "与你的节点的每个连接都是加密的。每个节点都会证明一个密钥：这是它的身份，每次启动都保持不变。如果它的运营者念给你的密钥不同，可能有人插在中间。",
    encryptionFull:
      "与其他节点的每个连接都是加密的。我们主动连接的节点会证明它的密钥：这是它的身份，每次启动都保持不变。如果它的运营者念给你的密钥不同，可能有人插在中间。连接到我们的节点或钱包所给出的密钥不是身份：Keystead 每次都会生成一个新的。",
    notConnected: "没有连接到任何其他节点。",
    nodesInUse: "正在使用的节点",
    address: "地址",
    direction: "方向",
    theirBlock: "连接时对方的区块",
    key: "密钥",
    clientPeer: "连接到我们的轻钱包或聊天应用",
    inboundPeer: "对方连接到我们",
    outboundPeer: "我们连接到对方",
    chatRelays: "聊天中继",
    relayKeysIntro:
      "你的每个聊天中继在首次出现时证明的密钥。只有中继显示同一个密钥时，聊天才会读取它。请它的运营者把密钥念给你（Keystead 节点启动时会打印出来）；如果不一致，请移除该中继。",
    relayKeys: "聊天中继密钥",
    notSeenYet: "尚未见到",
    log: "日志",
    logIntro:
      "自打开钱包以来应用做过的事，最新的在前：最近 500 条事件，只保存在内存中，锁定钱包时清除。它不包含地址、金额、交易 ID、密码和助记词，也不包含任何能指向你在区块链上的钱的内容。但它会显示事情发生的时间，所以只分享给你信任的人，比如你自己提交的错误报告。",
    copied: "已复制",
    copyLog: "复制日志",
    nothingLogged: "还没有日志。",
    logLines: "日志行",
    console: "控制台",
    consoleNeedsFull: "控制台从这台电脑自己的节点读取数据，所以需要全节点模式。你可以在设置的“连接”中切换。",
    consoleIntro:
      "从这台电脑自己的节点读取数据，例如 {info}，或 {block} 后跟一个区块哈希。它不能发送、挖矿或更改任何东西：付款请通过“发送”进行。在这里输入的内容不会保存。",
    command: "命令",
    running: "正在运行…",
    run: "运行",
    consoleOutput: "控制台输出",
  },
  updates: {
    networkNames: {
      mainnet: "主网",
      testnet: "测试网络",
      regtest: "本地测试网络",
    },
    notChecked: "尚未检查。",
    checkedJustNow: "刚刚检查过。",
    checkedMinutesAgo: (minutes: number) => `${minutes} 分钟前检查过。`,
    checkedHoursAgo: (hours: number) => `${hours} 小时前检查过。`,
    checkedOn: (date: string) => `检查于 ${date}。`,
    checkingBuild: "正在检查此版本…",
    notSwitchedOn: "此版本尚未开启更新功能。",
    ready: (version: string) => `版本 ${version} 已就绪。由 Keystead 团队签名 · 签名已验证 ✓`,
    checkingForNew: "正在检查新版本…",
    upToDate: (checked: string) => `已是最新版本。${checked}`,
    heading: "更新",
    updateNow: "立即更新",
    notSwitchedOnTitle: "此版本未开启更新功能",
    checking: "正在检查…",
    checkNow: "立即检查",
    whatsNew: (version: string) => `${version} 新功能`,
    confirmTitle: (version: string) => `更新到 Keystead ${version}？`,
    updating: "正在更新…",
    updateAndRestart: "更新并重启",
    notNow: "以后再说",
    autoCheck: "自动检查更新",
    backgroundNote: "新版本会在后台下载并验证签名。在你点击“立即更新”之前，不会安装任何东西。",
    onlyFromApp:
      "更新只来自此应用内部，并且始终由 Keystead 团队签名。绝不要通过别人发给你的链接安装 Keystead 更新。",
    updateKeystead: "更新 Keystead。",
    fromTeam: "来自 Keystead 团队。",
    dismissLabel: "关闭此消息",
    dismiss: "关闭",
    criticalKicker: "来自 Keystead 团队的重要消息",
    pleaseUpdate: "请更新 Keystead",
    remindLater: "稍后提醒我",
    criticalFine: "此消息由 Keystead 团队签名，并已由本应用验证。团队绝不会向你索要助记词或密码。",
  },
  details: {
    sent: (amount: string) => `你发送了 ${amount}`,
    movedToSelfUnknown: "你把钱转到了自己的另一个地址",
    movedToSelf: (amount: string) => `你把 ${amount} 转到了自己的另一个地址`,
    mined: (amount: string) => `你通过挖矿赚到了 ${amount}`,
    stakingReward: (amount: string) => `你的质押投票为你赚到了 ${amount}`,
    staked: (amount: string) => `你把 ${amount} 转入了质押`,
    unstaked: (amount: string) => `你从质押中取出了 ${amount}`,
    onItsWay: (amount: string) => `${amount} 正在到账`,
    received: (amount: string) => `你收到了 ${amount}`,
    waitingForConfirmation: "等待确认",
    confirmingReceived: "确认中，大约 1 分钟。确认之前你不能使用这笔钱。",
    confirming: "确认中，大约 1 分钟。",
    confirmed: "已确认",
    final: "已最终确认",
    inBlock: (block: number | null) => `在区块 ${block} 中。`,
    cantBeReversedSuffix: "它无法撤回。",
    // Blocks come about a minute apart.
    finalIn: (n: number) =>
      plural("zh-CN", n, {
        other: `大约 ${n} 分钟后最终确认：从那以后它就无法撤回。`,
      }),
    possiblyCancelled: "可能已取消",
    possiblyCancelledText:
      "质押者可能已投票取消这个区块。它早于此版本应用开始检查的位置，所以按你的大多数节点所说来判断。请把它视为未最终确认；全节点模式会自行检查。",
    notSpendableYet: "暂不可用",
    spendableIn: (n: number) =>
      plural("zh-CN", n, {
        other: `大约 ${n} 分钟后可用（还需 ${n} 个区块）。`,
      }),
    unstakedUnlock: "取消质押的币大约一天后解锁。侧边栏中的“赚取”会显示确切时间。",
    copyFailed: "无法复制。请选中 ID 后手动复制。",
    didNotGoThrough: "这笔付款没有成功",
    noLongerShowing: "已不再显示",
    loading: "正在加载…",
    receivedGone: "这笔付款已不在到账途中。发送方可能已取消或替换了它。你的钱包里没有任何钱流出。",
    ownPaymentDropped:
      "网络在它进入区块之前就丢弃了它，这笔钱已重新显示在你的钱包里。在你进行下一笔付款之前，如果网络上有人转发它，它仍可能成功。你的下一笔付款会用到其中一部分相同的钱，所以两笔中只有一笔能成功，你可以放心重新发送。",
    notInHistory: "这笔交易不在你的钱包记录中。",
    toSelfPending:
      "它又在等待进入区块，所以转到那个地址的金额和作为找零退回的金额，要等确认后才会显示。只有网络手续费离开了你的钱包。",
    onlyFeeLeft: "只有网络手续费离开了你的钱包。",
    when: "时间",
    to: "收款方",
    recipientAddress: "收款地址",
    recipientNotRecorded: "这台电脑上没有记录。钱包只记录从这台电脑发出的付款的收款方。",
    paidToYourAddress: "付到你的地址",
    networkFee: "网络手续费",
    totalLeft: "离开你钱包的总额",
    confirmations: "确认数",
    transactionId: "交易 ID",
    copied: "已复制",
    copyId: "复制 ID",
  },
  connection: {
    /**
     * Said wherever light mode can be chosen (ADR 0034, "The limit of a light
     * wallet", as changed by header-v4 §4.6: the votes are checked here now).
     */
    lightWarning:
      "轻量模式使用其他人的节点。它会自己检查挖矿工作量和质押者的投票，" +
      "但无法看到全节点能看到的一切。如果你使用的每个节点都由同一个攻击者运营，" +
      "或者有人拥有大量算力和旧质押者的密钥，秘密维持一条链超过大约一天，" +
      "它就可能向你显示网络其他部分拒绝的付款。大额资金请使用全节点模式。" +
      "挖矿和新的质押也需要全节点模式。",
    /** The honest limit of the check after time away (header-v4 §4.5, "Staleness"). */
    lightAwayNote:
      "应用关闭超过大约 9.5 小时后，只有在不同网络上至少 4 个节点对最新区块一致时，" +
      "它才会把质押者的投票视为已检查。这让单个攻击者更难骗过它，但并不能证明任何事。" +
      "如果一致的节点太少，应用会把这些区块视为只有挖矿支撑，直到应用更新覆盖它们。" +
      "列出至少 4 个位于不同网络的节点可以避免这种情况。",
    /** Said when light mode's list is the built-in seed nodes (ADR 0083). */
    seedsNote:
      "这些是 Keystead 的起始节点，由 Keystead 项目运营。也请添加由其他人运营的节点，" +
      "这样你就不会只依赖一个运营者。",
    /** Said beside the switch that makes this computer findable (ADR 0084). */
    acceptNote:
      "这样其他节点就可以连接到这台电脑，并把它的网络地址告诉新节点，" +
      "有助于网络壮大。你的地址会公开。默认开启，除非你关闭它。",
    upnpNote:
      "如果你的路由器允许，应用会请求它打开一个端口，让你家以外的节点能连接到这里。" +
      "如果你想自己设置路由器，请关闭此项。",
    legend: "本应用的连接方式",
    full: "这台电脑上的全节点（推荐）：自己检查每个区块",
    light: "轻量模式：启动快、占用磁盘少，使用其他人的节点",
    nodesToUse: "要使用的节点",
    nodesToConnect: "要连接的节点（可选）",
    nodesHint: "每行一个，例如 192.0.2.7:39333。",
    helpNetwork: "帮助网络：允许其他节点连接到这台电脑",
    openPort: "自动在我的路由器上打开端口（UPnP）",
    countStats: "将此节点计入 Keystead 网络统计",
    reachTitle: "其他节点无法连接到这台电脑",
    reachBody:
      "钱包运行正常，会主动连接其他节点。但外部节点无法连进来，所以这台电脑不能帮助新节点找到网络，也不能作为辅助节点运行。通常是 Windows 防火墙或路由器挡住了它们。",
    firewallAllow: "允许 Keystead 通过 Windows 防火墙",
    firewallAllowNote: (port: number) =>
      `Windows 会请求一次权限。该规则只放行 Keystead 的 ${port} 端口，且仅限专用网络。`,
    firewallDone: "Keystead 已在专用网络上被允许通过 Windows 防火墙。",
    privateHow:
      "Windows 常把家庭网络设为公用网络，那里规则不生效。在你信任的网络（例如家里）上，把它设为专用：设置、网络和 Internet、你的 Wi-Fi 或以太网连接、网络配置文件类型、专用。",
    routerHow: (port: number) =>
      `路由器：把 TCP 端口 ${port} 转发到这台电脑（通常在“端口转发”或“虚拟服务器”里），或开启 UPnP。`,
    manualHow:
      "想手动设置？Windows 安全中心、防火墙和网络保护、允许应用通过防火墙、更改设置：在 Keystead 旁勾选“专用”（若未列出，用“允许其他应用”）。",
    otherSystemsHow: (port: number) =>
      `要解决，请在这台电脑的防火墙中允许端口 ${port} 的入站 TCP 连接，并在路由器上把该端口转发到这台电脑（或在那里开启 UPnP）。`,
    countStatsNote:
      "这台电脑每天连接一次 Keystead 的某个种子服务器，告知它在线：当天的随机 ID 和它运行的版本。种子服务器在那一刻能看到这台电脑的网络地址，只记录其所在国家，不保存任何地址；也没有任何东西能把一天和下一天联系起来。网络页面就是这样统计节点的。关闭后，每天的连接也会停止。",
    oneNode: "只有一个节点时，不显示池总额和质押收益率。添加第二个节点即可看到。",
    save: "保存连接设置",
    restarting: "正在重启…",
    restartNow: "立即重启",
    saved: "已保存。",
    lightAfterRestart: "轻量模式将在重启后启用。",
    fullAfterRestart: "全节点模式将在重启后启用。",
    nodeListAfterRestart: "节点列表将在重启后使用。",
    lockedFirstSuffix: "你的钱包会先被锁定；你的钱不受影响。",
    saveFirst: "请先保存更改：重启时使用的是已保存的设置。",
  },
  addressBook: {
    whoAreYouPaying: "你要付款给谁？",
    done: "完成",
    editAddressBook: "编辑地址簿",
    remove: (name: string) => `移除 ${name}`,
    someoneNew: "+ 新联系人",
    saveToAddressBook: "保存到地址簿",
    theirName: "对方的名字",
    namePlaceholder: "起个名字，例如 妈妈 或 储蓄",
    labelFor: (address: string) => `${address} 的标签`,
    labelPlaceholder: "标签，例如 房租 或 挖矿",
    saveLabel: "保存标签",
    myAddresses: "我的地址",
    noLabel: "无标签",
    shownNow: "当前显示",
    paid: "已收款",
    notPaidYet: "尚未收款",
    showAddress: "显示此地址",
    changeLabel: "更改标签",
    addLabel: "添加标签",
    labelForNew: "新地址的标签",
    newAddress: "新地址",
    privacyNote:
      "给每个人使用一个新地址可以让你的记录更私密。每个地址都来自你的同一组助记词，标签只保存在这台电脑上。",
  },
  sendChoices: {
    customRateError: (max: number) => `请输入每字节的基本单位整数，范围 1 到 ${max}。`,
    legend: "手续费和币（高级）",
    networkFee: "网络手续费",
    low: "低",
    lowHint:
      "每字节 1 个基本单位，网络最低值。网络繁忙时，付款可能需要等待，或被丢弃而根本不会发出；那样钱会回到你的钱包。",
    normal: "普通",
    normalHint: "每字节 2 个基本单位。简单模式使用的就是这个。",
    high: "高",
    highHint: "每字节 5 个基本单位。区块满时排在较低手续费的前面。",
    custom: "自定义",
    customHint: (max: number) => `你自己设定的费率，每字节 1 到 ${max} 个基本单位。`,
    feeRate: "手续费率（每字节基本单位）",
    chooseCoins: "选择要花费的币",
    chooseCoinsHint: "否则钱包会选用所需最少的币。",
    yourCoins: "你的币",
    privacyNote:
      "一起花费多枚币，会让任何查看区块链的人知道它们属于同一个人。你勾选的币会全部花掉；剩余部分会作为找零退回给你。",
    loadingCoins: "正在加载你的币…",
    noCoins: "你还没有币。",
    confirmations: (n: number) => `${n} 个确认`,
    maturing: (blocks: number) => `挖矿奖励，还需 ${blocks} 个区块后可用`,
    unlocking: (blocks: number) => `已取消质押，还需 ${blocks} 个区块后可用`,
    coinsChosen: (n: number) =>
      plural("zh-CN", n, {
        other: `已选择 ${n} 枚币：{total}，未计手续费。`,
      }),
  },
  signMessage: {
    copyFailed: "无法复制。请选中签名后手动复制。",
    signWarning: "只签名你自己写的、并且理解的文字。签名不能转走钱，但可以被用来声称你同意了某件事。",
    signWith: "用你的这个地址签名",
    message: "消息",
    messageHint: (count: number) => `最多 1,000 个字符（当前 ${count} 个）。会严格按所写内容签名。`,
    approveNote: "随后你的电脑会在单独的窗口中请你批准这些确切的文字。在你在那里批准之前，不会签名任何内容。",
    sign: "签名",
    signature: "签名",
    signatureHint: "把它和消息以及你的地址一起发送。",
    copied: "已复制",
    copySignature: "复制签名",
    theirAddress: "对方的地址",
    theMessage: "消息内容",
    theMessageHint: "必须与对方发送的完全一致：每个空格和每一行都算数。换行按普通换行（LF）读取。",
    theSignature: "签名",
    check: "验证",
    valid:
      "✓ 有效。这条消息是由控制此地址的人签名的。不过任何人都可以转发签名：要确认和你交谈的人拥有这个地址，请让对方签名一句由你选定的话。",
    notValid: "✗ 无效。签名与这条消息和地址不匹配。不要相信它。",
    heading: "签名或验证消息",
    intro: "不转动任何钱就证明你拥有某个地址，或验证别人的证明。",
    signOrVerify: "签名或验证",
    signWithMine: "用我的地址签名",
    verifyOther: "验证别人的签名",
  },
  scanQr: {
    paymentIntro: "把摄像头对准地址或收款请求，或使用它的图片。在发送任何东西之前，你仍会检查所有内容。",
    cameraNotAllowed: "摄像头权限未被允许。你可以在系统设置中允许，或改用图片。",
    cameraFailed: "无法启动摄像头。你可以改用图片。",
    noCodeFound: "那张图片中没有找到二维码。试试拍得更近一些，或裁剪到只剩二维码。",
    heading: "扫描二维码",
    startingCamera: "正在启动摄像头…",
    useCamera: "使用摄像头",
    cameraOn: "摄像头已开启",
    cameraView: "摄像头画面",
    choosePicture: "选择图片",
    pasteHint: "或者在这里粘贴截图（Ctrl+V）。",
    close: "关闭",
  },
  rawTransaction: {
    kinds: {
      pay: "付款",
      stake: "质押",
      unbonding: "已取消质押，解锁中",
      data: "数据（无币）",
      extension: "为以后的升级保留",
    },
    notOnNode: "这台电脑的节点目前没有这笔交易。如果它刚刚确认，请稍后重试。",
    copied: "已复制。",
    copyFailed: "无法复制。请选中文本后手动复制。",
    saved: "已保存。",
    label: "原始交易",
    hide: "隐藏原始交易",
    show: "显示原始交易",
    summary: (size: number, version: number, lockTime: number) =>
      `${size} 字节 · 版本 ${version} · 锁定时间 ${lockTime}`,
    coinbaseSuffix: " · 区块奖励：它不花费任何币",
    spends: "花费",
    inputs: "输入",
    yourCoin: (amount: string | null) => `你的币，${amount} KSTD`,
    notYourCoin: "不是你的币",
    pays: "支付",
    outputs: "输出",
    yoursSuffix: " · 你的",
    rewardsTo: "奖励给 {address}",
    hex: "十六进制",
    copyHex: "复制十六进制",
    saveFile: "另存为文件",
  },
  notices: {
    neverAsks: "Keystead 绝不会发送索要你的助记词或密码的通知。如果你看到这样的通知，那就是诈骗。",
    heading: "通知",
    backToWallet: "返回钱包",
    empty: "自你打开钱包以来没有通知。",
    security: "安全",
    isNew: "（新）",
    openSettings: "打开设置",
    openChat: "打开聊天",
    listScope: "此列表涵盖钱包打开期间的时间，锁定钱包时会清空。",
  },
};
