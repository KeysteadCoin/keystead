// Draft translation (es), not yet checked by a native speaker.
import type { Messages } from "../en";
// Shared words and the app frame (App.tsx, components.tsx, api.ts).
export const common: Messages["common"] = {
  language: "Idioma",
  draftTranslation:
    "Traducción preliminar, todavía no revisada por un hablante nativo. Si algo se lee mal o no queda claro, cambia a inglés antes de enviar dinero o cambiar un ajuste de seguridad.",
  somethingWentWrong: "Algo salió mal.",
  starting: "Iniciando…",
  back: "Atrás",
  connectionTitle: "Cómo se conecta esta app",
  connectionIntro:
    "Puedes cambiar esto más tarde en Configuración. Si no estás seguro, quédate con el nodo completo: es la opción más segura.",
  testNetworkBadge: "Red de prueba: estas monedas no tienen valor",
  setupStep: (step: number, of: number) => `Paso ${step} de ${of}`,
  setupProgress: "Progreso de la configuración",
  // Said once, in the always-visible figures, while KSTD has no price (ADR 0094, step 2).
  priceNote: "Los valores en dólares aparecerán cuando KSTD tenga un precio de mercado.",
  // The app itself (Rust, not this page) asks for the approval in a window of its own,
  // so nothing on the page can send money by itself (pentest F-17).
  approveHint:
    "Luego tu computadora te pregunta una vez más, en una ventana propia, mostrando el monto y la dirección. No se envía nada hasta que lo apruebes ahí.",
  // The same, for a staking move (review M4): it pays no one, so no address.
  approveMoveHint:
    "Luego tu computadora te pregunta una vez más, en una ventana propia, mostrando el monto. No pasa nada hasta que lo apruebes ahí.",
  passwordTooShort: "Usa al menos 8 caracteres.",
  passwordsDiffer: "Las dos contraseñas no coinciden.",
  qrOfAddress: "Código QR de tu dirección",
  loading: "Cargando…",
  stillLoading:
    "Sigue cargando. La billetera está ocupada, a menudo sincronizando una moneda. Esta parte aparecerá en cuanto responda.",
  couldNotLoad: (reason: string) => `Esta parte no se pudo cargar: ${reason}`,
  retry: "Reintentar",
};
