// Draft translation (ru), not yet checked by a native speaker.
import type { Messages } from "../en";
// Shared words and the app frame (App.tsx, components.tsx, api.ts).
export const common: Messages["common"] = {
  language: "Язык",
  draftTranslation:
    "Черновой перевод, ещё не проверенный носителем языка. Если что-то звучит неверно или непонятно, переключитесь на английский, прежде чем отправлять деньги или менять настройку безопасности.",
  somethingWentWrong: "Что-то пошло не так.",
  starting: "Запуск…",
  back: "Назад",
  connectionTitle: "Как приложение подключается к сети",
  connectionIntro:
    "Это можно изменить позже в настройках. Если не уверены, оставьте полный узел: это самый безопасный вариант.",
  testNetworkBadge: "Тестовая сеть: эти монеты ничего не стоят",
  setupStep: (step: number, of: number) => `Шаг ${step} из ${of}`,
  setupProgress: "Ход настройки",
  // Said once, in the always-visible figures, while KSTD has no price (ADR 0094, step 2).
  priceNote: "Суммы в долларах появятся, когда у KSTD будет рыночная цена.",
  // The app itself (Rust, not this page) asks for the approval in a window of its own,
  // so nothing on the page can send money by itself (pentest F-17).
  approveHint:
    "Затем компьютер спросит ещё раз, в отдельном окне, с суммой и адресом. Ничего не отправится, пока вы не подтвердите это там.",
  // The same, for a staking move (review M4): it pays no one, so no address.
  approveMoveHint:
    "Затем компьютер спросит ещё раз, в отдельном окне, с суммой. Ничего не произойдёт, пока вы не подтвердите это там.",
  passwordTooShort: "Используйте не меньше 8 символов.",
  passwordsDiffer: "Пароли не совпадают.",
  qrOfAddress: "QR-код вашего адреса",
  loading: "Загрузка…",
  stillLoading:
    "Всё ещё загружается. Кошелёк занят, часто синхронизирует монету. Этот раздел появится, как только он ответит.",
  couldNotLoad: (reason: string) => `Не удалось загрузить этот раздел: ${reason}`,
  retry: "Повторить",
};
