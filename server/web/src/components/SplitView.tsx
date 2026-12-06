import { ArrowLeft } from "lucide-react";
import type * as React from "react";
import { Button } from "@/components/ui/button";
import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "@/components/ui/resizable";
import { useNarrowViewport } from "../hooks/useNarrowViewport";
import { useKeyboardScope } from "../keyboard";

export type SplitViewProps = {
  list: React.ReactNode;
  detail: React.ReactNode;
  hasDetail: boolean;
  onCloseDetail?: () => void;
  listLabel?: string;
  detailLabel?: string;
  resizeLabel?: string;
  backLabel?: string;
  defaultListSize?: number;
  minListSize?: number;
  minDetailSize?: number;
};

export function SplitView({
  list,
  detail,
  hasDetail,
  onCloseDetail,
  listLabel = "List",
  detailLabel,
  resizeLabel = "Resize panels",
  backLabel = "Back to list",
  defaultListSize = 38,
  minListSize = 20,
  minDetailSize = 30,
}: SplitViewProps) {
  const isNarrow = useNarrowViewport();

  useKeyboardScope(
    {
      escape: () => {
        if (!isNarrow || !hasDetail || !onCloseDetail) return false;
        onCloseDetail();
        return true;
      },
    },
    ["global"],
  );

  const listPane = (
    <section aria-label={listLabel} className="flex h-full min-h-0 flex-col overflow-y-auto bg-card">
      {list}
    </section>
  );

  const detailContent = detailLabel ? (
    <section aria-label={detailLabel} className="flex h-full min-h-0 flex-1 flex-col overflow-y-auto bg-card p-5">
      {detail}
    </section>
  ) : (
    <div className="flex h-full min-h-0 flex-1 flex-col overflow-y-auto bg-card p-5">{detail}</div>
  );

  if (isNarrow) {
    if (hasDetail) {
      return (
        <div className="flex min-h-0 flex-1 flex-col overflow-hidden bg-card">
          {onCloseDetail ? (
            <div className="flex shrink-0 items-center border-b border-divider px-3 py-1.5">
              <Button variant="ghost" size="sm" onClick={onCloseDetail}>
                <ArrowLeft aria-hidden="true" className="size-4" />
                {backLabel}
              </Button>
            </div>
          ) : null}
          {detailContent}
        </div>
      );
    }
    return <div className="flex min-h-0 flex-1 flex-col overflow-hidden bg-card">{listPane}</div>;
  }

  return (
    <ResizablePanelGroup direction="horizontal" className="min-h-0 flex-1">
      <ResizablePanel defaultSize={defaultListSize} minSize={minListSize}>
        {listPane}
      </ResizablePanel>
      <ResizableHandle aria-label={resizeLabel} className="mx-0 w-1 rounded-none bg-border hover:bg-input data-[resize-handle-state=drag]:bg-primary" />
      <ResizablePanel defaultSize={100 - defaultListSize} minSize={minDetailSize}>
        {detailContent}
      </ResizablePanel>
    </ResizablePanelGroup>
  );
}
