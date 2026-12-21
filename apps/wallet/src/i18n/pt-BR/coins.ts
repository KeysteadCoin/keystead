// Draft translation (pt-BR), not yet checked by a native speaker.
import type { Messages } from "../en";
import { plural } from "../plural";

// Strings for screens/Bitcoin.tsx, Ethereum.tsx, Monero.tsx, Solana.tsx.
export const coins: Messages["coins"] = {
  // A coin's name in running text ("Receive bitcoin"); Latin script stays
  // undeclined in Russian.
  names: { bitcoin: "bitcoin", litecoin: "litecoin" },
  /** Words the coins' screens share. Coin names and tickers come in as arguments. */
  shared: {
    priceNotAvailable: "preço ainda indisponível",
    testCoins: "moedas de teste, sem valor",
    /** `dollars` is already written out, "$3,000.00". */
    aboutDollars: (dollars: string) => `cerca de ${dollars}`,
    priceOutOfDate: " (preço desatualizado)",
    outOfDate: " (desatualizado)",
    perCoin: (price: string, ticker: string) => ` · $${price} por ${ticker}`,
    atBlock: (height: string) => ` · bloco ${height}`,
    inYourWallet: "Na sua carteira (só as suas chaves podem movê-lo)",
    canBeSentNow: "Pode ser enviado agora.",
    /** `what` is an amount with its ticker, or several joined. */
    notSpendableYet: (what: string) => `Ainda não disponível para gastar: ${what}`,
    plusNotSpendableYet: (amount: string, ticker: string) =>
      `+${amount} ${ticker} ainda não disponíveis para gastar`,
    open: (name: string) => `Abrir ${name}`,
    receive: (what: string) => `Receber ${what}`,
    send: (what: string) => `Enviar ${what}`,
    giveAddress: (what: string) =>
      `Passe este endereço para quem vai pagar você em ${what}, ou deixe a pessoa ler o código.`,
    qrLabel: (what: string) => `Código QR do seu endereço ${what}`,
    yourAddress: (what: string) => `Seu endereço ${what}`,
    copyFailed: "Não foi possível copiar. Selecione o endereço e copie manualmente.",
    copied: "Copiado",
    copyAddress: "Copiar endereço",
    waitTitle: "Este pagamento espera 24 horas",
    waitBody:
      "{amount} para {address} é um pagamento grande para um endereço que você nunca pagou antes. Para proteger você de golpes, ele só pode ser enviado daqui a 24 horas. Nada é assinado até lá, e você pode cancelar a qualquer momento.",
    goBack: "Voltar",
    waitThenSend: "Esperar 24 horas e depois enviar",
    checkBeforeSend: "Confira antes de enviar",
    youAreSending:
      "Você está enviando {amount} para {address}. Com a taxa da rede de {fee}, {total} vão sair da sua carteira. Isso não pode ser desfeito.",
    newRecipient:
      "Você nunca enviou para este endereço. Confira cada caractere: dinheiro enviado para um endereço errado não pode ser recuperado.",
    approveInWindow: "Aprove na janela que abriu…",
    sendNow: "Enviar agora",
    paymentsWaiting: (what: string) => `Pagamentos em ${what} aguardando`,
    waitingItem: "{amount} para {address}",
    readyToSend: " · pronto para enviar",
    canBeSentFrom: (when: string) => ` · pode ser enviado a partir de ${when}`,
    reviewAndSend: "Revisar e enviar",
    cancelThisPayment: "Cancelar este pagamento",
    canSendUpTo: "Você pode enviar até {amount}",
    canSendUpToLessFee: "Você pode enviar até {amount}, menos a taxa da rede.",
    sentOnItsWay: (network: string) => `Enviado. Está a caminho da rede ${network}: {txid}`,
    /** `list` is the waiting list's heading, quoted. */
    scheduled: (amount: string, when: string, list: string) =>
      `Agendado. ${amount} pode ser enviado a partir de ${when}; vai aparecer em "${list}".`,
    theirAddress: (name: string) => `O endereço ${name} da pessoa`,
    amount: "Valor",
    reviewSend: "Revisar envio",
    history: (name: string) => `Histórico de ${name}`,
    noPayments: (what: string) => `Nenhum pagamento em ${what} ainda.`,
    sent: (amount: string, ticker: string) => `Enviado ${amount} ${ticker}`,
    received: (amount: string, ticker: string) => `Recebido ${amount} ${ticker}`,
    notInBlockYet: "Ainda não está em um bloco",
    confirming: (n: number, needed: number) => `Confirmando (${n} de ${needed} blocos)`,
    confirmed: (n: number) =>
      plural("pt-BR", n, { one: `Confirmado (${n} bloco)`, other: `Confirmado (${n} blocos)` }),
    speedUp: "Acelerar",
  },
  /** Bitcoin, and Litecoin on the same screens: `lower` is the coin's name mid-sentence. */
  btc: {
    confirmWords:
      "Pagamentos em Bitcoin normalmente são confirmados em até uma hora. Se estiver demorando, você pode acelerar pelo Histórico.",
    arriving: "chegando, ainda não está em um bloco",
    change: "troco do seu próprio pagamento, até entrar em um bloco",
    maturing: "recompensas de mineração, até amadurecerem",
    leftToday: (left: string) => `Você ainda pode enviar cerca de $${left} hoje (todas as moedas juntas).`,
    onlySendHere: (lower: string) =>
      `Envie só ${lower} para cá. Outras moedas enviadas para este endereço são perdidas.`,
    /** The bold start of `highFee`. */
    highFeeStrong: (fee: string) => `A taxa da rede é de ${fee}`,
    highFee: "{fee}, mais de um décimo do que você está enviando.",
    highFeeHelp: "Se não era isso que você queria, volte e envie mais, ou escolha uma taxa menor.",
    feeWholeNumber: (unit: string) => `Digite a taxa como um número inteiro de ${unit}, ou deixe em branco.`,
    feeRate: (unit: string) => `Taxa (${unit})`,
    feeRateHint: "Deixe em branco para usar a taxa atual da rede.",
    waitingNote: (n: number, lower: string) =>
      plural("pt-BR", n, {
        one: `Um pagamento em ${lower} está aguardando: veja Enviar ${lower}.`,
        other: `${n} pagamentos em ${lower} estão aguardando: veja Enviar ${lower}.`,
      }),
    // NATIVE REVIEW before mainnet (BTC review): gettingReady, readyChecked, readyLeft, readyThen.
    gettingReady: (lower: string) => `Preparando ${lower} para sua nova carteira`,
    readyChecked: (checked: number, ofAbout: number) =>
      `${checked.toLocaleString("pt-BR")} de cerca de ${ofAbout.toLocaleString("pt-BR")} blocos verificados`,
    // NATIVE REVIEW before mainnet (LTC review M-4): restoringHistory.
    restoringHistory: (name: string, block: number, of: number) =>
      `Restaurando o histórico de ${name}: bloco ${block.toLocaleString("pt-BR")} de ${of.toLocaleString("pt-BR")}. Pode levar uma hora; seu saldo aparece quando terminar.`,
    readyLeft: (secs: number) => {
      if (secs < 60) return "Falta menos de um minuto";
      const min = Math.round(secs / 60);
      if (min < 90) return plural("pt-BR", min, { one: "Falta cerca de um minuto", other: `Faltam cerca de ${min} minutos` });
      const h = Math.round(min / 60);
      return plural("pt-BR", h, { one: "Falta cerca de uma hora", other: `Faltam cerca de ${h} horas` });
    },
    readyThen: "Seu endereço aparece aqui quando terminar. Você pode sair desta tela: continua em andamento.",
  },
  ltc: {
    confirmWords: "Pagamentos em Litecoin normalmente são confirmados em poucos minutos.",
  },
  eth: {
    usdcOnEthereum: "USDC na Ethereum",
    giveAddress: "Passe este endereço para quem vai pagar você, ou deixe a pessoa ler o código.",
    receiveNoteUsdc:
      "O USD Coin funciona na Ethereum: este é o mesmo endereço do seu ETH. Envie só ETH e USDC para cá, por enquanto na rede de teste da Ethereum (Sepolia). Outras moedas enviadas para este endereço são perdidas. É o mesmo endereço que o MetaMask mostra para sua frase de recuperação.",
    receiveNoteEth:
      "Seu USDC usa este mesmo endereço. Envie só ETH e USDC para cá, por enquanto na rede de teste da Ethereum (Sepolia). Outras moedas enviadas para este endereço são perdidas. É o mesmo endereço que o MetaMask mostra para sua frase de recuperação.",
    usdcFreeze: "A emissora do USDC, a Circle, pode congelar o USDC de qualquer endereço.",
    youAreSendingEth:
      "Você está enviando {amount} para {address}. Com uma taxa da rede de no máximo {fee}, no máximo {total} vão sair da sua carteira. Isso não pode ser desfeito.",
    youAreSendingUsdc:
      "Você está enviando {amount} para {address}, com uma taxa da rede de no máximo {fee}. Isso não pode ser desfeito.",
    usdcFeeInEth: "O USD Coin funciona na Ethereum, então a taxa é paga com um pouco de ETH.",
    timing:
      "Normalmente entra em um bloco em até um minuto; a pessoa que você pagar pode gastá-lo quando a Ethereum o tornar definitivo, cerca de 13 minutos depois. A taxa cobrada normalmente é menor que o máximo mostrado.",
    highFee: "A taxa da rede pode ser maior que um décimo do que você está enviando.",
    paymentsWaiting: "Pagamentos em ETH e USDC aguardando",
    canSendUpToUsdc: "Você pode enviar até {amount}. A taxa é paga em ETH.",
    networkFee: "Taxa da rede",
    speedLow: "Baixa (pode demorar se as taxas subirem)",
    speedMedium: "Média",
    speedHigh: "Alta (mais rápida)",
    cancelTitle: "Cancelar este pagamento?",
    speedUpTitle: "Acelerar este pagamento?",
    cancelExplain:
      "No lugar dele, esta carteira paga nada a si mesma, com uma taxa maior. Se o cancelamento entrar em um bloco primeiro, o pagamento nunca acontece; se o pagamento chegar lá primeiro, o cancelamento não faz nada.",
    speedUpExplain: "O mesmo pagamento é enviado de novo com uma taxa maior, para entrar em um bloco mais cedo.",
    newFee: (extra: string) =>
      `Nova taxa da rede: no máximo {fee} (${extra} ETH a mais contam no limite de hoje).`,
    cancelThePayment: "Cancelar o pagamento",
    speedItUp: "Acelerar",
    onTheirWay: "A caminho",
    sentToNetwork: "Enviado para a rede Ethereum: {txid}",
    cancelling: (what: string) => `Cancelando: ${what}`,
    signedAgo: (minutes: number, fee: string) =>
      plural("pt-BR", minutes, {
        one: `· assinado há ${minutes} minuto · taxa de no máximo ${fee} ETH`,
        other: `· assinado há ${minutes} minutos · taxa de no máximo ${fee} ETH`,
      }),
    speedUpCancel: "Acelerar o cancelamento",
    cancelPayment: "Cancelar pagamento",
    useHigherFee: "Usar a taxa maior mesmo assim",
    toAddress: " para {address}",
    fromAddress: " de {address}",
    derived: " · calculado a partir do seu saldo; o remetente não é mostrado",
    fee: (fee: string) => `· taxa ${fee} ETH`,
    feeUpTo: (fee: string) => `· taxa de até ${fee} ETH`,
    aboutTime: (when: string) => `· por volta de ${when}`,
    ethereumBlock: (block: number) => ` · bloco Ethereum ${block}`,
    stillChecking:
      "Alguns dos seus pagamentos em ETH e USDC ainda estão sendo verificados e vão aparecer aqui quando estiverem prontos.",
    noPayments: "Nenhum pagamento em ETH ou USDC ainda.",
    /** Joins "0.1 ETH" and "5 USDC". */
    and: " e ",
    confirmingNote: "Recebido; pode ser gasto quando a Ethereum o tornar definitivo, em cerca de 13 minutos.",
    receiveButton: "Receber",
  },
  xmr: {
    stillLooking: "Ainda procurando seus XMR",
    receiveNote:
      "Envie só XMR para cá, por enquanto na rede de teste da Monero (stagenet). Outras moedas enviadas para este endereço são perdidas. Cada vez que você recebe, ganha um endereço novo, para que quem paga não consiga ligar seus pagamentos; todos eles pertencem à sua única frase de recuperação, e o Cake Wallet também os encontra.",
    receiveSpendNote:
      "O dinheiro que você recebe pode ser gasto depois de 10 blocos, cerca de 20 minutos. A Monero esconde os valores e quem pagou quem, então só esta carteira consegue ver que o dinheiro é seu.",
    newAddress: "Novo endereço",
    mainAddress:
      "Endereço principal (aparece nas exportações; é melhor receber pagamentos em um endereço novo): {address}",
    yourMainAddress: "Seu endereço XMR principal",
    youAreSending:
      "Você está enviando {amount} para {address}. Com a taxa da rede de no máximo {fee} (normalmente bem menos), no máximo {total} vão sair da sua carteira. Isso não pode ser desfeito.",
    timing:
      "A outra carteira pode gastá-lo depois de 10 blocos, cerca de 20 minutos. Até o seu pagamento entrar em um bloco, as moedas que ele usa não contam como disponíveis para você gastar.",
    handedToNodes:
      "Entregue aos nós da Monero. Conta como enviado quando estiver em um bloco, em poucos minutos: {txid}",
    /** Advanced mode's fee priority for a payment (monerod's first three). */
    priorityLegend: "Com que rapidez deve ir?",
    priorityLow: "Lento e mais barato",
    priorityNormal: "Normal",
    priorityElevated: "Mais rápido (taxa maior)",
    priorityHint:
      "Uma taxa maior faz o pagamento entrar num bloco mais cedo quando o Monero está movimentado. O máximo que pode custar é o mesmo em cada opção.",
    /** The priority chosen, restated on the review (Advanced mode). */
    priorityChosen: "Velocidade da taxa: {speed}",
    /** Faster's rate was above the wallet's most per unit of weight (XMR review #7). */
    feeCapped:
      "A taxa da rede Monero para Mais rápido está acima do máximo que esta carteira paga agora, então este pagamento paga esse máximo e pode demorar mais do que Mais rápido costuma levar.",
    tryAgainNow: "Você pode tentar o pagamento de novo agora.",
    /** The bold start of `ringExplain`. */
    ringFailed: "Não foi possível fazer um pagamento da última vez.",
    ringExplain:
      "{failed} Para manter seus pagamentos privados, a Monero mistura cada um com outros da blockchain. Tentar de novo mostra aos nós da Monero um pouco mais sobre quais moedas são suas, por isso a carteira espera você decidir. Se falhou porque os nós não responderam, é melhor esperar um pouco antes.",
    tryAgain: "Tentar de novo",
    chooseMonth: "Escolha um mês e um ano.",
    findTitle: "Encontrar seus XMR",
    findIntro:
      "A Monero esconde quem é dono do quê, então esta carteira procura na própria blockchain o dinheiro que é seu. Ela precisa saber por onde começar.",
    usedElsewhere: "Você já usou estas palavras em outra carteira, como o Cake Wallet?",
    usedYes: "Sim, ou não tenho certeza",
    usedNo: "Não, só no Keystead",
    searchAllNote:
      "A carteira procura na blockchain inteira. É lento: pode levar muitas horas, e o app precisa ficar aberto. Enquanto isso, você pode usar o resto da carteira.",
    searchEverything: "Procurar em tudo",
    whenMade: "Mais ou menos quando você criou esta carteira?",
    whenMadeNote:
      "A busca começa uma semana antes dessa data. Se não tiver certeza, escolha um mês anterior: só demora mais.",
    startLooking: "Começar a procurar",
    heavyBlock: (height: number) =>
      `O bloco Monero ${height} é pesado demais para ser verificado rapidamente, então a carteira parou nele para manter este computador respondendo. Liberá-lo pode deixar o computador ocupado por um tempo.`,
    letThrough: "Liberar",
    aboutMinutes: (n: number) =>
      plural("pt-BR", n, { one: `cerca de ${n} minuto`, other: `cerca de ${n} minutos` }),
    aboutHours: (n: number) => plural("pt-BR", n, { one: `cerca de ${n} hora`, other: `cerca de ${n} horas` }),
    /** `time` is `aboutMinutes` or `aboutHours`. */
    confirmingIncoming: (n: number, needed: number, time: string) =>
      `Ainda não disponível para gastar: confirmando, ${n} de ${needed} blocos (falta ${time})`,
    lockedUntilBlock: (block: string) =>
      `Ainda não disponível para gastar: quem enviou bloqueou até o bloco ${block}`,
    lockedUntilTime: (time: string) => `Ainda não disponível para gastar: quem enviou bloqueou até ${time}`,
    locked: "Ainda não disponível para gastar: quem enviou bloqueou",
    stillLookingHistory: "Ainda procurando na blockchain da Monero: alguns pagamentos podem estar faltando.",
    miningReward: (amount: string) => `Recompensa de mineração ${amount} XMR`,
    sendingAtMost: (amount: string) => `Enviando no máximo ${amount} XMR`,
    networkFee: (fee: string) => ` · taxa da rede ${fee} XMR`,
    feeIncluded: " · taxa da rede incluída",
    someChange: " · uma parte volta como troco",
    lockedNote:
      "O dinheiro em Monero pode ser gasto 10 blocos depois de chegar, cerca de 20 minutos (recompensas de mineração depois de 60 blocos, cerca de 2 horas).",
    onTheirWay: (n: number) =>
      plural("pt-BR", n, {
        one: `${n} pagamento está a caminho. A carteira o entrega de novo aos nós da Monero a cada 2 minutos até ele entrar em um bloco.`,
        other: `${n} pagamentos estão a caminho. A carteira os entrega de novo aos nós da Monero a cada 2 minutos até entrarem em um bloco.`,
      }),
    lookingFrom: (block: string) => ` · procurando a partir do bloco ${block}`,
    screenNote:
      "Este computador não consegue impedir capturas desta tela. Confirme que ninguém pode vê-la, e não compartilhe sua tela.",
    exportTitle: "Exportar chaves Monero",
    exportIntro:
      "Para usar os XMR desta carteira em outra carteira Monero. Sua frase de recuperação já cobre isso: você só precisa disto para uma carteira que não aceita as palavras do Keystead.",
    whatToShow: "O que mostrar",
    viewOnly: "Só visualização: deixa outra carteira ver estes XMR, mas não gastá-los",
    everything: "Tudo: a semente Monero de 25 palavras e a chave de gasto, que podem gastá-los",
    /** The bold start of `fullWarning`. */
    fullWarningStrong: "As 25 palavras e a chave de gasto podem gastar todos estes XMR.",
    fullWarning:
      "{strong} Qualquer pessoa que as vir pode pegá-los. Sua frase de recuperação também cobre todas as outras moedas desta carteira.",
    understood: "Entendo, e ninguém pode ver minha tela",
    walletPassword: "A senha da sua carteira",
    cancel: "Cancelar",
    checking: "Verificando…",
    show: "Mostrar",
    yourKeys: "Suas chaves Monero",
    yourViewOnly: "Sua exportação Monero só de visualização",
    network: "Rede",
    mainAddressLabel: "Endereço principal",
    restoreHeight: "Altura de restauração",
    restoreHeightUnknown: "Desconhecida: restaure desde o início da blockchain (mais lento)",
    privateViewKey: "Chave privada de visualização",
    privateSpendKey: "Chave privada de gasto",
    seedTitle: "Semente Monero de 25 palavras",
    restoreHelp:
      "No Monero GUI, Feather, Cake Wallet ou Monerujo, escolha restaurar a partir de uma semente de 25 palavras e informe a altura de restauração acima.",
    writeDown: "Anote isto à mão se precisar. Não é possível copiar daqui.",
    savedTo:
      "Salvo, criptografado, em {path}. A ferramenta de recuperação do Keystead (kstd-xmr-recover --open) abre o arquivo com a senha dele.",
    choosePassword:
      "Escolha uma senha para o arquivo. Sem ela, ninguém consegue abrir o arquivo, nem você. Não guarde o arquivo em pastas que sincronizam com a nuvem. Ele nunca substitui um arquivo que já esteja lá.",
    filePassword: "Senha do arquivo (pelo menos 8 caracteres)",
    filePasswordAgain: "A senha do arquivo de novo",
    chooseWhere: "Escolher onde salvar",
    saveAnyway: "Salvar lá mesmo assim",
    saveEncrypted: "Salvar criptografado…",
    doneHide: "Pronto, ocultar",
    filePasswordsDiffer: "As duas senhas do arquivo não são iguais.",
  },
  sol: {
    keptForRent: (amount: string) => `+${amount} SOL reservados para o aluguel`,
    receiveNote:
      "Envie só SOL para cá, por enquanto na rede de teste da Solana (devnet). Outras moedas enviadas para este endereço são perdidas. Este é o mesmo endereço que o Phantom e o Solflare mostram para sua frase de recuperação.",
    timing: "Pagamentos em SOL normalmente chegam em até um minuto.",
    highFee: "A taxa da rede é maior que um décimo do que você está enviando.",
    stillChecking:
      "Alguns dos seus pagamentos em SOL ainda estão sendo verificados e vão aparecer aqui quando estiverem prontos.",
    failed: (amount: string) => `Pagamento Solana com falha: taxa de ${amount} SOL`,
    /** `sign` is "−" or "+". */
    other: (sign: string, amount: string) => `Outra atividade na Solana: ${sign}${amount} SOL`,
    refused: "Recusado pela rede",
    confirmed: "Confirmado",
    rentNote:
      "A Solana exige que toda conta em uso mantenha este valor (o mínimo de aluguel, ou rent), então esta carteira o deixa lá.",
  },
};
