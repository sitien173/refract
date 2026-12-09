import { describe, expect, it } from "vitest";
import { fixed } from "./format";

describe("fixed", () => {
  it("formats fixed-point numbers like Python, rounding exact ties to even", () => {
    // Expected strings checked with python3: f"{x:.Nf}".
    expect(fixed(0.125, 2)).toBe("0.12");
    expect(fixed(0.375, 2)).toBe("0.38");
    expect(fixed(2.675, 2)).toBe("2.67");
    expect(fixed(0.5, 0)).toBe("0");
    expect(fixed(1.5, 0)).toBe("2");
    expect(fixed(9.5, 0)).toBe("10");
    expect(fixed(0.25, 1)).toBe("0.2");
    expect(fixed(0, 2)).toBe("0.00");
  });
});
