import { DashboardApiError } from "../api";

export function formatMiniAppError(error: unknown, fallback = "Unable to load data."): string {
  if (error instanceof DashboardApiError) {
    switch (error.status) {
      case 401:
        return "Telegram session expired or invalid. Close and reopen this app from Telegram.";
      case 403:
        return "Access denied. This Telegram account is not authorized to view Refract.";
      case 404:
        return "Requested item was not found.";
      case 429:
        return "Too many requests. Wait a moment and try again.";
      case 503:
        return "Refract daemon is not running. Start the daemon and try again.";
      default:
        return error.message || fallback;
    }
  }
  if (error instanceof Error && error.message) {
    return error.message;
  }
  return fallback;
}
