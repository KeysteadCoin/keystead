// Draft translation (pt-BR), not yet checked by a native speaker.
import type { Messages } from "../en";
// Shared words and the app frame (App.tsx, components.tsx, api.ts).
export const common: Messages["common"] = {
  language: "Idioma",
  draftTranslation:
    "Tradução provisória, ainda não revisada por um falante nativo. Se algo parecer errado ou confuso, mude para o inglês antes de enviar dinheiro ou alterar uma configuração de segurança.",
  somethingWentWrong: "Algo deu errado.",
  starting: "Iniciando…",
  back: "Voltar",
  connectionTitle: "Como este app se conecta",
  connectionIntro:
    "Você pode mudar isso depois em Configurações. Se não tiver certeza, mantenha o nó completo: é a opção mais segura.",
  testNetworkBadge: "Rede de teste: estas moedas não têm valor",
  setupStep: (step: number, of: number) => `Etapa ${step} de ${of}`,
  setupProgress: "Progresso da configuração",
  // Said once, in the always-visible figures, while KSTD has no price (ADR 0094, step 2).
  priceNote: "Os valores em dólar aparecem quando o KSTD tiver um preço de mercado.",
  // The app itself (Rust, not this page) asks for the approval in a window of its own,
  // so nothing on the page can send money by itself (pentest F-17).
  approveHint:
    "Depois, seu computador pergunta mais uma vez, em uma janela própria, mostrando o valor e o endereço. Nada é enviado até você aprovar lá.",
  // The same, for a staking move (review M4): it pays no one, so no address.
  approveMoveHint:
    "Depois, seu computador pergunta mais uma vez, em uma janela própria, mostrando o valor. Nada acontece até você aprovar lá.",
  passwordTooShort: "Use pelo menos 8 caracteres.",
  passwordsDiffer: "As duas senhas não são iguais.",
  qrOfAddress: "Código QR do seu endereço",
  loading: "Carregando…",
  stillLoading:
    "Ainda carregando. A carteira está ocupada, muitas vezes sincronizando uma moeda. Esta parte aparece assim que ela responder.",
  couldNotLoad: (reason: string) => `Esta parte não pôde ser carregada: ${reason}`,
  retry: "Tentar novamente",
};
