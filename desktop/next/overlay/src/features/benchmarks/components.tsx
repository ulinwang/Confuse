import { useSyncExternalStore, type MouseEvent } from "react";
import { Bookmark, BookmarkCheck } from "@langfuse/icons";
import { toast } from "sonner";
import { Button } from "@/src/components/ui/button";
import { useDesktopLocale } from "@/src/confuse/DesktopLocale";
import {
  createBenchmarkFavorites,
  emptyFavoriteIds,
  favoritesStorageKey,
} from "./state.mjs";

const favorites = createBenchmarkFavorites(() => window.localStorage);

function subscribeToFavorites(listener: () => void) {
  const unsubscribe = favorites.subscribe(listener);
  function onStorage(event: StorageEvent) {
    if (event.key === favoritesStorageKey || event.key === null) listener();
  }
  window.addEventListener("storage", onStorage);
  return () => {
    unsubscribe();
    window.removeEventListener("storage", onStorage);
  };
}

export function useBenchmarkFavorites() {
  return useSyncExternalStore(subscribeToFavorites, favorites.getSnapshot, () => emptyFavoriteIds);
}

const capabilityLabels = {
  coding: "Software engineering",
  agents: "Agents and tools",
  "reasoning-science": "Reasoning and science",
  "knowledge-work": "Knowledge work",
  "knowledge-reliability": "Knowledge and reliability",
  multilingual: "Multilingual",
  "long-context": "Long context",
  "instruction-following": "Instruction following",
  multimodal: "Multimodal",
  overall: "Overall",
};

const kindLabels = {
  benchmark: "Benchmark",
  index: "Composite index",
  leaderboard: "Leaderboard",
};

const statusLabels = {
  current: "In current use",
  baseline: "Established baseline",
};

export function useBenchmarkLabels() {
  const { t } = useDesktopLocale();
  return {
    capabilityLabel: (value: keyof typeof capabilityLabels) => t(capabilityLabels[value]),
    kindLabel: (value: keyof typeof kindLabels) => t(kindLabels[value]),
    statusLabel: (value: keyof typeof statusLabels) => t(statusLabels[value]),
  };
}

export function BookmarkButton({
  id, name, saved, iconOnly, className, onRemoved,
}: {
  id: string;
  name: string;
  saved: boolean;
  iconOnly?: boolean;
  className?: string;
  onRemoved?: () => void;
}) {
  const { t } = useDesktopLocale();
  const Icon = saved ? BookmarkCheck : Bookmark;
  const label = saved ? t("Remove {name} from favorites", { name }) : t("Add {name} to favorites", { name });

  function toggle(event: MouseEvent<HTMLButtonElement>) {
    try {
      favorites.toggle(id);
      if (saved && document.activeElement === event.currentTarget) onRemoved?.();
    } catch {
      toast.error(t("Could not save benchmark favorites."));
    }
  }

  return (
    <Button
      type="button"
      variant={iconOnly ? "ghost" : "outline"}
      size={iconOnly ? "icon" : "default"}
      aria-label={iconOnly ? label : undefined}
      aria-pressed={saved}
      className={className}
      title={iconOnly ? label : undefined}
      onClick={toggle}
    >
      <Icon size="base" aria-hidden />
      {!iconOnly && <span className="ms-1.5">{saved ? t("Saved to favorites") : t("Add to favorites")}</span>}
    </Button>
  );
}
