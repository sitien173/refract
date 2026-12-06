import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useEffect } from "react";
import { type CardState, moveCard } from "../api";

/** Moves a card from the dialog or a drop; the board's move announcement reports success once the card list refetches. */
export function useCardMove(openCardId: string | null, move: typeof moveCard = moveCard) {
  const queryClient = useQueryClient();
  const mutation = useMutation({
    mutationFn: ({ cardId, state }: { cardId: string; state: CardState }) => move(cardId, state),
    retry: false,
    onSettled: (_data, _error, { cardId }) => {
      // A refused move can mean the card changed elsewhere, so refetch on failure too.
      void queryClient.invalidateQueries({ queryKey: ["cards"] });
      void queryClient.invalidateQueries({ queryKey: ["card", cardId] });
    },
  });

  const { reset, mutate } = mutation;
  // biome-ignore lint/correctness/useExhaustiveDependencies: openCardId is the trigger, not a value read here
  useEffect(() => reset(), [openCardId, reset]);

  return {
    move: (cardId: string, state: CardState) => mutate({ cardId, state }),
    busy: mutation.isPending,
    error: mutation.error ? mutation.error.message : null,
  };
}
