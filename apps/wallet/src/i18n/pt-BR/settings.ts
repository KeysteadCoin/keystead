// Draft translation (pt-BR), not yet checked by a native speaker.
import type { Messages } from "../en";
import { plural } from "../plural";

// Strings for screens/Settings.tsx.
export const settings: Messages["settings"] = {
  title: "Configurações",
  backToWallet: "Voltar à carteira",
  sectionsLabel: "Seções das configurações",
  sections: {
    security: "Segurança e recuperação",
    spending: "Segurança de envios",
    display: "Exibição",
    notifications: "Notificações",
    chat: "Chat",
    connection: "Conexão",
    coins: "Moedas",
    about: "Sobre e atualizações",
  },
  password: "Senha",
  saved: "Salvo.",
  save: "Salvar",
  cancel: "Cancelar",
  turnOnAdvanced: "Para ver ou alterar isso, ative o Modo avançado.",
  limits: {
    dollarsTitle: "Todas as moedas, em dólares",
    dollarsNote: "Somado em todas as moedas que têm preço, pela mediana de várias corretoras.",
    kstdTitle: "KSTD, até ter um preço de mercado",
    kstdNote: "Até o KSTD ter um preço de mercado, os pagamentos em KSTD contam aqui, em KSTD.",
    noLimit: "Sem limite",
    perDay: (amount: string) => `${amount} em qualquer período de 24 horas`,
    neverWait: "Nunca esperar",
    orMore: (amount: string) => `${amount} ou mais`,
    savedLater: (time: string) =>
      `Salvo. O que for mais rígido vale agora; a parte mais flexível passa a valer em ${time}. Você pode cancelar até lá.`,
    savedPendingCancelled: "Salvo. Vale agora, e a mudança que estava aguardando foi cancelada.",
    savedNow: "Salvo. Vale agora.",
    cancelled: "Cancelado. Suas configurações continuam como estão.",
    sendingLimitLabel: "Limite de envio:",
    leftNow: (amount: string) => `restam ${amount} agora`,
    largeWaitLabel: "Pagamentos grandes para endereços novos esperam 24 horas:",
    pending: (time: string, limit: string, large: string) =>
      `Aguardando para valer em ${time}: limite de envio ${limit}; pagamentos grandes ${large}.`,
    notYou: "Se você não pediu isso, ou se alguém mandou você fazer, cancele.",
    cancelChange: "Cancelar esta mudança",
    sendingLimit: "Limite de envio",
    recommended: (choice: string) => `${choice} (recomendado)`,
    countsAsLarge: "Pagamentos considerados grandes",
    passwordHint: "Necessária só para deixar as regras mais flexíveis.",
  },
  prices: {
    stopsOnUndo: (time: string) =>
      `Os preços deixam de ser buscados em ${time}. Você pode reativá-los até lá.`,
    fetchedAgain: "Os preços voltaram a ser buscados.",
    title: "Preços",
    fetched: "Os preços são buscados em várias corretoras a cada poucos minutos.",
    notFetched: "Os preços não estão sendo buscados.",
    offTakesTime:
      "Desativar isto leva 24 horas e exige sua senha: isso protege seu limite diário.",
    stopsOn: (time: string) => `Os preços deixam de ser buscados em ${time}.`,
    notYou: "Se você não pediu isso, ou se alguém mandou você fazer, mantenha-os ativados.",
    keepFetching: "Continuar buscando preços",
    stop: "Parar de buscar preços",
    fetchAgain: "Buscar preços de novo",
  },
  spending: {
    title: "Segurança de envios",
    intro:
      "Estas regras protegem você se alguém apressar ou enganar você para enviar dinheiro. Deixá-las mais rígidas vale na hora. Deixá-las mais flexíveis exige sua senha e leva 24 horas, para que ninguém consiga convencer você a fazer isso pelo telefone.",
    paused: "Os envios estão pausados porque o registro de segurança foi redefinido.",
    startsOn: (time: string) => `Eles voltam em ${time}.`,
    startsAfterSync: "Eles voltam 24 horas depois que a carteira se atualizar com a rede da próxima vez.",
  },
  display: {
    title: "Exibição",
    advanced: "Modo avançado: também taxas, detalhes técnicos e registros",
    textSize: "Tamanho do texto",
    highContrast: "Alto contraste",
    theme: "Tema",
    themeSystem: "Igual ao deste computador",
    themeLight: "Claro",
    themeDark: "Escuro",
  },
  notifications: {
    title: "Notificações",
    intro:
      "A própria carteira mostra estas notificações enquanto está aberta. Nenhum servidor participa, então ninguém mais fica sabendo quando você recebe um pagamento.",
    received: "Dinheiro recebido",
    rewards: "Cada recompensa de mineração ou de staking",
    amounts: "Mostrar valores nas notificações (elas podem aparecer na tela bloqueada)",
    chat: "Novas mensagens no chat (quem escreveu, nunca o que escreveu)",
    security:
      "Segurança: pagamentos agendados prontos, mudanças nas configurações de segurança, envios pausados (sempre ativado)",
  },
  chat: {
    title: "Chat",
    notSetUp: "O chat não está configurado neste computador. Abra a aba Chat para configurá-lo.",
    nameSaved: "Nome salvo.",
    nameLabel: "Seu nome no chat",
    nameHint: "As pessoas com quem você conversa veem este nome.",
    saveName: "Salvar nome",
    relays: "Relays",
    relaysSaved: "Relays salvos. Seus contatos foram avisados da mudança.",
    saveRelays: "Salvar relays",
    backupPending: "Seus contatos ganham backup, criptografado, nos seus relays assim que o chat sincronizar.",
    backedUpAt: (time: string) =>
      `O último backup dos seus contatos, criptografado, nos seus relays foi em ${time}.`,
  },
  connection: {
    title: "Conexão",
    offline: "Sem conexão no momento · a carteira continua tentando",
    connectedTo: (n: number) =>
      plural("pt-BR", n, { one: `Conectado a ${n} nó`, other: `Conectado a ${n} nós` }),
    syncing: (nodes: string) => `${nodes} · atualizando`,
    stuck: (nodes: string) => `${nodes} · sem blocos novos há algum tempo`,
    upToDate: (nodes: string) => `${nodes} · atualizado`,
    checking: "Verificando…",
    turnOnAdvanced: "Para ver ou alterar como ele se conecta, ative o Modo avançado.",
    runningNow: "Funcionando agora: {mode}.",
    light: "modo leve, usando nós de outras pessoas",
    full: "nó completo neste computador",
  },
  security: {
    title: "Segurança",
    neverAsks:
      "O Keystead nunca pede suas palavras de recuperação nem sua senha em uma mensagem, um e-mail ou uma ligação.",
    checkup: "Revisão das palavras de recuperação",
    lastChecked: (date: string) =>
      `Última revisão: ${date}. Faça uma vez por ano para saber que sua cópia em papel funciona.`,
    never: "nunca",
    checkWords: "Conferir minhas palavras de recuperação",
    passwordIntro:
      "Confirme que você ainda tem suas palavras de recuperação anotadas. As palavras não são mostradas; você digita algumas delas a partir da sua cópia em papel.",
    yourPassword: "Sua senha",
    continue: "Continuar",
    wordNumber: (n: number) => `Palavra número ${n}`,
    check: "Conferir",
    noMatch: "Isso não confere. Verifique sua cópia em papel e tente de novo.",
    passed: "Suas palavras de recuperação estão corretas. Guarde o papel em um lugar seguro.",
  },
  passwordChange: {
    tooShort: "A nova senha precisa ter pelo menos 8 caracteres.",
    differ: "As duas novas senhas não são iguais.",
    title: "Mudar sua senha",
    about:
      "A senha protege esta carteira neste computador. Mudá-la não muda suas palavras de recuperação. Uma nova senha precisa ter pelo menos 8 caracteres.",
    change: "Mudar senha",
    done: "Sua senha foi mudada. Use a nova a partir de agora.",
    current: "Senha atual",
    new: "Nova senha",
    again: "A nova senha de novo",
  },
  bitcoin: {
    title: "Bitcoin",
    intro:
      "Guarde bitcoin nesta carteira com a mesma frase de recuperação. Por enquanto, funciona só em redes de teste, enquanto está sendo verificado.",
    use: "Usar Bitcoin nesta carteira",
    offNeedsPassword:
      "Desativar o Bitcoin exige sua senha, e espera até que todas as trocas terminem.",
    keepOn: "Manter o Bitcoin ativado",
    turnOff: "Desativar o Bitcoin",
    tray: "Continuar rodando na bandeja do sistema quando a janela for fechada",
    trayNote: "Enquanto houver uma troca em aberto, o app sempre continua rodando na bandeja, para conseguir concluí-la.",
  },
  litecoin: {
    title: "Litecoin",
    intro:
      "Guarde litecoin nesta carteira com a mesma frase de recuperação. Por enquanto, funciona só em redes de teste, enquanto está sendo verificado.",
    use: "Usar Litecoin nesta carteira",
    offNeedsPassword:
      "Desativar o Litecoin exige sua senha, e espera até que todas as trocas de Litecoin terminem.",
    keepOn: "Manter o Litecoin ativado",
    turnOff: "Desativar o Litecoin",
  },
  solana: {
    title: "Solana",
    intro:
      "Guarde SOL nesta carteira com a mesma frase de recuperação (o mesmo endereço que o Phantom mostra). Por enquanto, funciona só na rede de teste da Solana.",
    privacy:
      "Seu saldo é consultado em servidores da Solana mantidos por empresas diferentes, e só é mostrado quando dois deles concordam. Enquanto o app está aberto, eles veem seu endereço SOL e seu endereço de internet (IP) a cada 30 segundos, mais ou menos. É o mesmo endereço SOL que o Phantom mostra na rede principal da Solana, então eles poderiam ligar os dois.",
    use: "Usar SOL nesta carteira",
  },
  ethereum: {
    title: "Ethereum e USD Coin",
    intro:
      "Guarde ETH e USDC nesta carteira com a mesma frase de recuperação (o mesmo endereço que o MetaMask mostra). Por enquanto, funciona só na rede de teste da Ethereum (Sepolia).",
    privacy:
      "Seus saldos são consultados em servidores da Ethereum mantidos por empresas diferentes (PublicNode, Tenderly e 1RPC), e só são mostrados quando dois deles concordam. Enquanto o app está aberto, eles veem seu endereço Ethereum e seu endereço de internet (IP) a cada 30 segundos, mais ou menos. É o mesmo endereço que o MetaMask mostra na rede principal da Ethereum, então eles poderiam ligar os dois.",
    usdcFreeze: "A emissora do USDC, a Circle, pode congelar o USDC de qualquer endereço.",
    use: "Usar ETH e USDC nesta carteira",
  },
  monero: {
    chooseMonth: "Escolha um mês e um ano.",
    searchingAgain: "Procurando seus XMR de novo a partir dessa data.",
    title: "Monero",
    intro:
      "Guarde XMR nesta carteira com a mesma frase de recuperação (o Cake Wallet encontra o mesmo dinheiro). Por enquanto, funciona só na rede de teste da Monero (stagenet).",
    nodes:
      "A carteira baixa blocos da Monero de nós públicos mantidos por quatro pessoas diferentes (monerodevs, Seth For Privacy, boldsuck e xmr-tw), só os usa quando dois concordam, e encontra seu dinheiro neste computador: sua chave privada de visualização nunca sai dele. Os nós veem seu endereço de internet (IP). Quando você paga, eles veem com quais moedas seu pagamento se mistura; na rede de teste isso passa por uma conexão sem criptografia, que qualquer pessoa na sua rede poderia observar.",
    use: "Usar XMR nesta carteira",
    scanFrom: (block: string) =>
      `Procurando seus XMR a partir do bloco Monero ${block}. Se estiver faltando dinheiro que você tinha antes disso, busque desde antes.`,
    searchFrom: "Buscar a partir de cerca de",
    searchEarlier: "Buscar desde antes",
    exportKeys: "Exportar chaves Monero…",
    ownNodeTitle: "Seu próprio nó Monero",
    ownNodeHelp:
      "Se você mantém seu próprio nó Monero (monerod), digite o endereço dele: https://, ou http:// sem criptografia só para um nó neste computador. A carteira passa a perguntar só a esse nó e confia apenas nas respostas dele; os nós públicos não são consultados. Por causa dessa confiança, usar um nó exige sua senha e vale 24 horas depois. Voltar aos nós públicos é imediato.",
    ownNodeLabel: "Endereço do nó",
    ownNodeSave: "Usar este nó",
    ownNodeClear: "Usar os nós públicos",
    ownNodeInUse: (url: string) => `Usando seu próprio nó: ${url}`,
    /** A node chosen, waiting out its 24 hours (XMR review #3). */
    ownNodeWaiting: (url: string, at: string) =>
      `Seu próprio nó ${url} será usado a partir de ${at}. Se não foi você que escolheu, cancele agora.`,
    ownNodeCancel: "Cancelar esta mudança",
  },
};
