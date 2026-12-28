import { ChevronRight } from "lucide-react";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import type { BoardSummary } from "../api";
import { BoardList, BoardRows } from "../components/BoardList";
import { doneBoardsByRepo } from "../lib/board";

export type BoardsIndexViewProps = {
  boards: BoardSummary[] | null;
  loading?: boolean;
  error?: string | null;
  onNavigate: (path: string) => void;
};

/** Every board: the open ones first, then one collapsed group of done boards for each repository. */
export function BoardsIndexView({ boards, loading, error, onNavigate }: BoardsIndexViewProps) {
  return (
    <main className="mx-auto flex w-full max-w-[1200px] flex-col gap-6 px-4 py-4 sm:px-6">
      <BoardList boards={boards} loading={loading} error={error} headingLevel={1} onNavigate={onNavigate} />
      {[...doneBoardsByRepo(boards ?? [])].map(([repo, done]) => (
        <Collapsible key={repo} className="rounded-lg bg-card px-4 shadow-card">
          <CollapsibleTrigger className="group min-h-10 text-sm font-medium">
            <ChevronRight aria-hidden="true" className="size-4 shrink-0 group-aria-expanded:rotate-90" />
            <span className="min-w-0 break-all">
              Done ({done.length}) <span className="font-mono text-muted-foreground">{repo || "Unknown project"}</span>
            </span>
          </CollapsibleTrigger>
          <CollapsibleContent className="border-t border-border">
            <BoardRows boards={done} onNavigate={onNavigate} />
          </CollapsibleContent>
        </Collapsible>
      ))}
    </main>
  );
}
