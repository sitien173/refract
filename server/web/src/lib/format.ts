/**
 * Formats like Python's `f"{value:.{digits}f}"`, which rounds exact ties to even where `toFixed` rounds them up.
 * Domain: finite, non-negative values below 1e21. `toFixed` switches to exponent notation from 1e21, and a
 * negative value would break the tie check.
 */
export function fixed(value: number, digits: number): string {
  const rounded = value.toFixed(digits);
  const exact = value.toFixed(100);
  const cut = exact.indexOf(".") + 1 + digits;
  const isTie = exact[cut] === "5" && /^0*$/.test(exact.slice(cut + 1));
  if (!isTie || Number(rounded[rounded.length - 1]) % 2 === 0) return rounded;
  return exact.slice(0, digits === 0 ? cut - 1 : cut);
}
