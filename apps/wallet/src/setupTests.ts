import "@testing-library/jest-dom/vitest";
import { beforeEach } from "vitest";
import { setShownNetwork } from "./testCoins";

// Screens rendered on their own show amounts as on mainnet; a test that
// renders App (or sets it) gets the network its status names.
beforeEach(() => setShownNetwork("mainnet"));
