// Draft translation (ru), not yet checked by a native speaker.
import type { Messages } from "../en";
import { plural } from "../plural";

// Strings for screens/Bitcoin.tsx, Ethereum.tsx, Monero.tsx, Solana.tsx.
export const coins: Messages["coins"] = {
  // A coin's name in running text ("Receive bitcoin"); Latin script stays
  // undeclined in Russian.
  names: { bitcoin: "Bitcoin", litecoin: "Litecoin" },
  /** Words the coins' screens share. Coin names and tickers come in as arguments. */
  shared: {
    priceNotAvailable: "цена пока недоступна",
    testCoins: "тестовые монеты, без стоимости",
    /** `dollars` is already written out, "$3,000.00". */
    aboutDollars: (dollars: string) => `примерно ${dollars}`,
    priceOutOfDate: " (цена устарела)",
    outOfDate: " (устарело)",
    perCoin: (price: string, ticker: string) => ` · $${price} за 1 ${ticker}`,
    atBlock: (height: string) => ` · блок ${height}`,
    inYourWallet: "В вашем кошельке (переместить это могут только ваши ключи)",
    canBeSentNow: "Можно отправить сейчас.",
    /** `what` is an amount with its ticker, or several joined. */
    notSpendableYet: (what: string) => `Пока нельзя потратить: ${what}`,
    plusNotSpendableYet: (amount: string, ticker: string) =>
      `+${amount} ${ticker} пока нельзя потратить`,
    open: (name: string) => `Открыть ${name}`,
    receive: (what: string) => `Получить ${what}`,
    send: (what: string) => `Отправить ${what}`,
    giveAddress: (what: string) =>
      `Дайте этот адрес тому, кто платит вам в ${what}, или дайте ему отсканировать код.`,
    qrLabel: (what: string) => `QR-код вашего адреса ${what}`,
    yourAddress: (what: string) => `Ваш адрес ${what}`,
    copyFailed: "Не удалось скопировать. Выделите адрес и скопируйте его вручную.",
    copied: "Скопировано",
    copyAddress: "Копировать адрес",
    waitTitle: "Этот платёж ждёт 24 часа",
    waitBody:
      "Платёж {amount} на адрес {address} — крупный платёж на адрес, на который вы раньше не платили. Чтобы защитить вас от мошенников, его можно будет отправить через 24 часа. До тех пор ничего не подписывается, и вы можете отменить его в любой момент.",
    goBack: "Назад",
    waitThenSend: "Подождать 24 часа и отправить",
    checkBeforeSend: "Проверьте перед отправкой",
    youAreSending:
      "Вы отправляете {amount} на адрес {address}. С комиссией сети {fee} из вашего кошелька уйдёт {total}. Это нельзя отменить.",
    newRecipient:
      "Вы ещё не отправляли на этот адрес. Проверьте каждый символ: деньги, отправленные на неверный адрес, вернуть невозможно.",
    approveInWindow: "Подтвердите в открывшемся окне…",
    sendNow: "Отправить",
    paymentsWaiting: (what: string) => `Ожидающие платежи ${what}`,
    waitingItem: "{amount} на адрес {address}",
    readyToSend: " · готов к отправке",
    canBeSentFrom: (when: string) => ` · можно отправить с ${when}`,
    reviewAndSend: "Проверить и отправить",
    cancelThisPayment: "Отменить этот платёж",
    canSendUpTo: "Можно отправить до {amount}",
    canSendUpToLessFee: "Можно отправить до {amount} за вычетом комиссии сети.",
    sentOnItsWay: (network: string) => `Отправлено. Платёж передан в сеть ${network}: {txid}`,
    /** `list` is the waiting list's heading, quoted. */
    scheduled: (amount: string, when: string, list: string) =>
      `Запланировано. ${amount} можно будет отправить с ${when}; платёж будет в разделе «${list}».`,
    theirAddress: (name: string) => `Адрес получателя ${name}`,
    amount: "Сумма",
    reviewSend: "Проверить отправку",
    history: (name: string) => `История: ${name}`,
    noPayments: (what: string) => `Платежей ${what} пока нет.`,
    sent: (amount: string, ticker: string) => `Отправлено ${amount} ${ticker}`,
    received: (amount: string, ticker: string) => `Получено ${amount} ${ticker}`,
    notInBlockYet: "Ещё не в блоке",
    confirming: (n: number, needed: number) =>
      plural("ru", needed, {
        one: `Подтверждается (${n} из ${needed} блока)`,
        few: `Подтверждается (${n} из ${needed} блоков)`,
        many: `Подтверждается (${n} из ${needed} блоков)`,
        other: `Подтверждается (${n} из ${needed} блока)`,
      }),
    confirmed: (n: number) =>
      plural("ru", n, {
        one: `Подтверждено (${n} блок)`,
        few: `Подтверждено (${n} блока)`,
        many: `Подтверждено (${n} блоков)`,
        other: `Подтверждено (${n} блока)`,
      }),
    speedUp: "Ускорить",
  },
  /** Bitcoin, and Litecoin on the same screens: `lower` is the coin's name mid-sentence. */
  btc: {
    confirmWords:
      "Платежи Bitcoin обычно подтверждаются в течение часа. Если платёж идёт медленно, его можно ускорить в Истории.",
    arriving: "поступает, ещё не в блоке",
    change: "сдача с вашего собственного платежа, пока она не попала в блок",
    maturing: "награды за майнинг, пока они не созреют",
    leftToday: (left: string) =>
      `Сегодня вы ещё можете отправить примерно на $${left} (все монеты вместе).`,
    onlySendHere: (lower: string) =>
      `Отправляйте сюда только ${lower}. Другие монеты, отправленные на этот адрес, будут потеряны.`,
    /** The bold start of `highFee`. */
    highFeeStrong: (fee: string) => `Комиссия сети: ${fee}`,
    highFee: "{fee} — это больше десятой части того, что вы отправляете.",
    highFeeHelp:
      "Если вы не это имели в виду, вернитесь назад и отправьте больше или выберите меньшую комиссию.",
    feeWholeNumber: (unit: string) =>
      `Введите комиссию целым числом (${unit}) или оставьте поле пустым.`,
    feeRate: (unit: string) => `Ставка комиссии (${unit})`,
    feeRateHint: "Оставьте пустым, чтобы использовать текущую ставку сети.",
    waitingNote: (n: number, lower: string) =>
      plural("ru", n, {
        one: `Ожидает ${n} платёж ${lower}: см. «Отправить ${lower}».`,
        few: `Ожидают ${n} платежа ${lower}: см. «Отправить ${lower}».`,
        many: `Ожидают ${n} платежей ${lower}: см. «Отправить ${lower}».`,
        other: `Ожидают ${n} платежа ${lower}: см. «Отправить ${lower}».`,
      }),
    // NATIVE REVIEW before mainnet (BTC review): gettingReady, readyChecked, readyLeft, readyThen.
    gettingReady: (lower: string) => `Готовим ${lower} для нового кошелька`,
    readyChecked: (checked: number, ofAbout: number) =>
      `Проверено ${checked.toLocaleString("ru")} из примерно ${ofAbout.toLocaleString("ru")} блоков`,
    // NATIVE REVIEW before mainnet (LTC review M-4): restoringHistory.
    restoringHistory: (name: string, block: number, of: number) =>
      `Восстанавливаем историю ${name}: блок ${block.toLocaleString("ru")} из ${of.toLocaleString("ru")}. Это может занять около часа; баланс появится, когда всё будет готово.`,
    readyLeft: (secs: number) => {
      if (secs < 60) return "Осталось меньше минуты";
      const min = Math.round(secs / 60);
      if (min < 90)
        return plural("ru", min, {
          one: `Осталось около ${min} минуты`,
          few: `Осталось около ${min} минут`,
          many: `Осталось около ${min} минут`,
          other: `Осталось около ${min} минут`,
        });
      const h = Math.round(min / 60);
      return plural("ru", h, {
        one: `Осталось около ${h} часа`,
        few: `Осталось около ${h} часов`,
        many: `Осталось около ${h} часов`,
        other: `Осталось около ${h} часов`,
      });
    },
    readyThen: "Адрес появится здесь, когда всё будет готово. Можно уйти с этого экрана: работа продолжится.",
  },
  ltc: {
    confirmWords: "Платежи Litecoin обычно подтверждаются за несколько минут.",
  },
  eth: {
    usdcOnEthereum: "USDC в сети Ethereum",
    giveAddress: "Дайте этот адрес тому, кто вам платит, или дайте ему отсканировать код.",
    receiveNoteUsdc:
      "USD Coin работает в сети Ethereum: это тот же адрес, что и для вашего ETH. Отправляйте сюда только ETH и USDC, пока что в тестовой сети Ethereum (Sepolia). Другие монеты, отправленные на этот адрес, будут потеряны. Это тот же адрес, который MetaMask показывает для вашей фразы восстановления.",
    receiveNoteEth:
      "Ваш USDC использует этот же адрес. Отправляйте сюда только ETH и USDC, пока что в тестовой сети Ethereum (Sepolia). Другие монеты, отправленные на этот адрес, будут потеряны. Это тот же адрес, который MetaMask показывает для вашей фразы восстановления.",
    usdcFreeze: "Эмитент USDC, компания Circle, может заморозить USDC на любом адресе.",
    youAreSendingEth:
      "Вы отправляете {amount} на адрес {address}. С комиссией сети не больше {fee} из вашего кошелька уйдёт не больше {total}. Это нельзя отменить.",
    youAreSendingUsdc:
      "Вы отправляете {amount} на адрес {address}, с комиссией сети не больше {fee}. Это нельзя отменить.",
    usdcFeeInEth: "USD Coin работает в сети Ethereum, поэтому комиссия платится небольшой суммой ETH.",
    timing:
      "Обычно попадает в блок в течение минуты; получатель сможет потратить деньги, когда Ethereum сделает платёж окончательным, примерно через 13 минут. Фактическая комиссия обычно меньше показанного максимума.",
    highFee: "Комиссия сети может оказаться больше десятой части того, что вы отправляете.",
    paymentsWaiting: "Ожидающие платежи ETH и USDC",
    canSendUpToUsdc: "Можно отправить до {amount}. Комиссия платится в ETH.",
    networkFee: "Комиссия сети",
    speedLow: "Низкая (может ждать, если комиссии вырастут)",
    speedMedium: "Средняя",
    speedHigh: "Высокая (быстрее всего)",
    cancelTitle: "Отменить этот платёж?",
    speedUpTitle: "Ускорить этот платёж?",
    cancelExplain:
      "Вместо него кошелёк платит сам себе ноль с более высокой комиссией. Если отмена попадёт в блок первой, платёж не состоится; если первым туда попадёт платёж, отмена ничего не изменит.",
    speedUpExplain:
      "Тот же платёж отправляется снова с более высокой комиссией, чтобы он быстрее попал в блок.",
    newFee: (extra: string) =>
      `Новая комиссия сети: не больше {fee} (дополнительные ${extra} ETH учитываются в сегодняшнем лимите).`,
    cancelThePayment: "Отменить платёж",
    speedItUp: "Ускорить",
    onTheirWay: "В пути",
    sentToNetwork: "Отправлено в сеть Ethereum: {txid}",
    cancelling: (what: string) => `Отмена: ${what}`,
    signedAgo: (minutes: number, fee: string) =>
      plural("ru", minutes, {
        one: `· подписано ${minutes} минуту назад · комиссия не больше ${fee} ETH`,
        few: `· подписано ${minutes} минуты назад · комиссия не больше ${fee} ETH`,
        many: `· подписано ${minutes} минут назад · комиссия не больше ${fee} ETH`,
        other: `· подписано ${minutes} минуты назад · комиссия не больше ${fee} ETH`,
      }),
    speedUpCancel: "Ускорить отмену",
    cancelPayment: "Отменить платёж",
    useHigherFee: "Всё равно взять более высокую комиссию",
    toAddress: " на адрес {address}",
    fromAddress: " с адреса {address}",
    derived: " · вычислено по вашему балансу; отправитель не показан",
    fee: (fee: string) => `· комиссия ${fee} ETH`,
    feeUpTo: (fee: string) => `· комиссия до ${fee} ETH`,
    aboutTime: (when: string) => `· примерно ${when}`,
    ethereumBlock: (block: number) => ` · блок Ethereum ${block}`,
    stillChecking:
      "Некоторые ваши платежи ETH и USDC ещё проверяются и появятся здесь, когда проверка закончится.",
    noPayments: "Платежей ETH и USDC пока нет.",
    /** Joins "0.1 ETH" and "5 USDC". */
    and: " и ",
    confirmingNote:
      "Получено; потратить можно будет, когда Ethereum сделает платёж окончательным, примерно через 13 минут.",
    receiveButton: "Получить",
  },
  xmr: {
    stillLooking: "Всё ещё ищем ваш XMR",
    receiveNote:
      "Отправляйте сюда только XMR, пока что в тестовой сети Monero (stagenet). Другие монеты, отправленные на этот адрес, будут потеряны. При каждом получении вы получаете новый адрес, чтобы плательщики не могли связать ваши платежи; все они относятся к вашей единой фразе восстановления, и Cake Wallet тоже их находит.",
    receiveSpendNote:
      "Полученные деньги можно потратить через 10 блоков, примерно через 20 минут. Monero скрывает суммы и то, кто кому платил, поэтому только этот кошелёк видит, что деньги ваши.",
    newAddress: "Новый адрес",
    mainAddress:
      "Основной адрес (показывается при экспорте; платежи лучше получать на новый адрес): {address}",
    yourMainAddress: "Ваш основной адрес XMR",
    youAreSending:
      "Вы отправляете {amount} на адрес {address}. С комиссией сети не больше {fee} (обычно гораздо меньше) из вашего кошелька уйдёт не больше {total}. Это нельзя отменить.",
    timing:
      "Другой кошелёк сможет потратить деньги через 10 блоков, примерно через 20 минут. Пока ваш платёж не попал в блок, монеты, которые он использует, не считаются доступными вам для трат.",
    handedToNodes:
      "Передано узлам Monero. Платёж будет считаться отправленным, когда попадёт в блок, через несколько минут: {txid}",
    /** Advanced mode's fee priority for a payment (monerod's first three). */
    priorityLegend: "Как быстро отправить?",
    priorityLow: "Медленно и дешевле всего",
    priorityNormal: "Обычно",
    priorityElevated: "Быстрее (комиссия выше)",
    priorityHint:
      "Чем выше комиссия, тем скорее платёж попадёт в блок, когда сеть Monero загружена. Максимальная стоимость одинакова для всех вариантов.",
    /** The priority chosen, restated on the review (Advanced mode). */
    priorityChosen: "Скорость комиссии: {speed}",
    /** Faster's rate was above the wallet's most per unit of weight (XMR review #7). */
    feeCapped:
      "Комиссия сети Monero для варианта «Быстрее» сейчас выше максимума, который платит этот кошелёк, поэтому платёж платит этот максимум и может пройти медленнее, чем обычно при «Быстрее».",
    tryAgainNow: "Теперь можно повторить платёж.",
    /** The bold start of `ringExplain`. */
    ringFailed: "В прошлый раз платёж не удалось провести.",
    ringExplain:
      "{failed} Чтобы ваши платежи оставались приватными, Monero смешивает каждый из них с другими из цепочки. Повторная попытка чуть больше показывает узлам Monero, какие монеты ваши, поэтому кошелёк ждёт вашего решения. Если платёж не прошёл, потому что узлы не ответили, лучше сначала немного подождать.",
    tryAgain: "Повторить",
    chooseMonth: "Выберите месяц и год.",
    findTitle: "Поиск вашего XMR",
    findIntro:
      "Monero скрывает, кому что принадлежит, поэтому кошелёк сам просматривает цепочку в поисках ваших денег. Ему нужно знать, с чего начать.",
    usedElsewhere: "Вы использовали эти слова в другом кошельке, например в Cake Wallet?",
    usedYes: "Да, или не уверен(а)",
    usedNo: "Нет, только в Keystead",
    searchAllNote:
      "Кошелёк просмотрит всю цепочку. Это медленно: может занять много часов, и приложение должно оставаться открытым. Пока идёт поиск, остальным кошельком можно пользоваться.",
    searchEverything: "Искать везде",
    whenMade: "Примерно когда вы создали этот кошелёк?",
    whenMadeNote:
      "Поиск начнётся за неделю до этого. Если не уверены, выберите месяц пораньше: это только займёт больше времени.",
    startLooking: "Начать поиск",
    heavyBlock: (height: number) =>
      `Блок Monero ${height} слишком тяжёлый, чтобы быстро его просмотреть, поэтому кошелёк остановился на нём, чтобы компьютер не тормозил. Если его пропустить в обработку, компьютер может быть занят какое-то время.`,
    letThrough: "Обработать",
    aboutMinutes: (n: number) =>
      plural("ru", n, {
        one: `примерно ${n} минута`,
        few: `примерно ${n} минуты`,
        many: `примерно ${n} минут`,
        other: `примерно ${n} минуты`,
      }),
    aboutHours: (n: number) =>
      plural("ru", n, {
        one: `примерно ${n} час`,
        few: `примерно ${n} часа`,
        many: `примерно ${n} часов`,
        other: `примерно ${n} часа`,
      }),
    /** `time` is `aboutMinutes` or `aboutHours`. */
    confirmingIncoming: (n: number, needed: number, time: string) =>
      `Пока нельзя потратить: подтверждается, блоков ${n} из ${needed} (осталось ${time})`,
    lockedUntilBlock: (block: string) =>
      `Пока нельзя потратить: отправитель заблокировал до блока ${block}`,
    lockedUntilTime: (time: string) => `Пока нельзя потратить: отправитель заблокировал до ${time}`,
    locked: "Пока нельзя потратить: отправитель заблокировал",
    stillLookingHistory: "Кошелёк ещё просматривает цепочку Monero: некоторых платежей может не хватать.",
    miningReward: (amount: string) => `Награда за майнинг ${amount} XMR`,
    sendingAtMost: (amount: string) => `Отправляется не больше ${amount} XMR`,
    networkFee: (fee: string) => ` · комиссия сети ${fee} XMR`,
    feeIncluded: " · комиссия сети включена",
    someChange: " · часть вернётся как сдача",
    lockedNote:
      "Деньги Monero можно потратить через 10 блоков после поступления, примерно через 20 минут (награды за майнинг — через 60 блоков, примерно через 2 часа).",
    onTheirWay: (n: number) =>
      plural("ru", n, {
        one: `${n} платёж в пути. Кошелёк повторно передаёт его узлам Monero каждые 2 минуты, пока он не попадёт в блок.`,
        few: `${n} платежа в пути. Кошелёк повторно передаёт их узлам Monero каждые 2 минуты, пока они не попадут в блок.`,
        many: `${n} платежей в пути. Кошелёк повторно передаёт их узлам Monero каждые 2 минуты, пока они не попадут в блок.`,
        other: `${n} платежа в пути. Кошелёк повторно передаёт их узлам Monero каждые 2 минуты, пока они не попадут в блок.`,
      }),
    lookingFrom: (block: string) => ` · поиск с блока ${block}`,
    screenNote:
      "Этот компьютер не может запретить снимки этого экрана. Убедитесь, что его никто не видит, и не показывайте свой экран другим.",
    exportTitle: "Экспорт ключей Monero",
    exportIntro:
      "Чтобы пользоваться XMR из этого кошелька в другом кошельке Monero. Ваша фраза восстановления уже покрывает его: это нужно только для кошелька, который не принимает слова Keystead.",
    whatToShow: "Что показать",
    viewOnly: "Только просмотр: другой кошелёк видит этот XMR, но не может его потратить",
    everything: "Всё: сид Monero из 25 слов и ключ траты, которыми можно его потратить",
    /** The bold start of `fullWarning`. */
    fullWarningStrong: "С помощью 25 слов и ключа траты можно потратить весь этот XMR.",
    fullWarning:
      "{strong} Любой, кто их увидит, может его забрать. Ваша фраза восстановления к тому же покрывает все остальные монеты в этом кошельке.",
    understood: "Я понимаю, и мой экран никто не видит",
    walletPassword: "Пароль вашего кошелька",
    cancel: "Отмена",
    checking: "Проверка…",
    show: "Показать",
    yourKeys: "Ваши ключи Monero",
    yourViewOnly: "Ваш экспорт Monero только для просмотра",
    network: "Сеть",
    mainAddressLabel: "Основной адрес",
    restoreHeight: "Высота восстановления",
    restoreHeightUnknown: "Неизвестна: восстанавливайте с начала цепочки (медленнее)",
    privateViewKey: "Приватный ключ просмотра",
    privateSpendKey: "Приватный ключ траты",
    seedTitle: "Сид Monero из 25 слов",
    restoreHelp:
      "В Monero GUI, Feather, Cake Wallet или Monerujo выберите восстановление из сида из 25 слов и укажите высоту восстановления, показанную выше.",
    writeDown: "Если они вам нужны, перепишите их от руки. Скопировать их отсюда нельзя.",
    savedTo:
      "Сохранено в зашифрованном виде: {path}. Инструмент восстановления Keystead (kstd-xmr-recover --open) открывает этот файл по его паролю.",
    choosePassword:
      "Придумайте пароль для файла. Без него никто не сможет открыть файл, включая вас. Не храните файл в папках, которые синхронизируются с облаком. Уже существующий файл никогда не перезаписывается.",
    filePassword: "Пароль файла (не меньше 8 символов)",
    filePasswordAgain: "Пароль файла ещё раз",
    chooseWhere: "Выбрать, куда сохранить",
    saveAnyway: "Всё равно сохранить туда",
    saveEncrypted: "Сохранить зашифрованным…",
    doneHide: "Готово, скрыть",
    filePasswordsDiffer: "Два пароля файла не совпадают.",
  },
  sol: {
    keptForRent: (amount: string) => `+${amount} SOL удерживается как арендный минимум`,
    receiveNote:
      "Отправляйте сюда только SOL, пока что в тестовой сети Solana (devnet). Другие монеты, отправленные на этот адрес, будут потеряны. Это тот же адрес, который Phantom и Solflare показывают для вашей фразы восстановления.",
    timing: "Платежи SOL обычно приходят в течение минуты.",
    highFee: "Комиссия сети больше десятой части того, что вы отправляете.",
    stillChecking:
      "Некоторые ваши платежи SOL ещё проверяются и появятся здесь, когда проверка закончится.",
    failed: (amount: string) => `Неудачный платёж Solana: комиссия ${amount} SOL`,
    /** `sign` is "−" or "+". */
    other: (sign: string, amount: string) => `Другие операции Solana: ${sign}${amount} SOL`,
    refused: "Отклонено сетью",
    confirmed: "Подтверждено",
    rentNote:
      "Solana требует, чтобы на каждом используемом счёте лежала такая сумма (арендный минимум), поэтому кошелёк её не трогает.",
  },
};
