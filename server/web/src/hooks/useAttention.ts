import { type AttentionItem, attentionItems } from "../lib/attention";
import { serverClockOffsetMs } from "../lib/overview";
import { useAttentionJobs, useSessionAsks } from "./queries";

const NONE: AttentionItem[] = [];

/** What waits for the user on any page. A failed request gives no items, so no page shows a partial or old count. */
export function useAttention(options?: { enabled?: boolean }): { items: AttentionItem[]; count: number; isError: boolean } {
  const enabled = options?.enabled ?? true;
  const asks = useSessionAsks({ enabled });
  const jobs = useAttentionJobs({ enabled });
  const isError = enabled && (asks.isError || jobs.isError);
  // Reading dataUpdatedAt renders after each poll, so a job that crosses the near-timeout limit appears.
  const offsetMs = jobs.data ? serverClockOffsetMs(jobs.data.now, jobs.dataUpdatedAt) : 0;
  const items = enabled && !isError ? attentionItems(asks.data?.items ?? [], jobs.data?.active ?? [], Date.now() + offsetMs) : NONE;
  return { items, count: items.length, isError };
}
