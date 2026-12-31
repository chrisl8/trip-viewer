import { createPortal } from "react-dom";
import { type CSSProperties, useEffect, useLayoutEffect, useRef, useState } from "react";
import clsx from "clsx";
import type { Trip } from "../../types/model";
import { ConfirmDeleteDialog } from "../manage/ConfirmDeleteDialog";
import { ExportClipDialog } from "./ExportClipDialog";

interface Props {
  trip: Trip;
  /** Visual style. "kebab" renders a vertical-dots button (sidebar);
   *  "icon" renders a slightly bigger square (table cells). */
  variant?: "kebab" | "icon";
}

/**
 * Per-trip kebab menu: "Export clip…" (all channels in one video) and
 * the two trip-level delete actions, "Delete originals…" (trash
 * sources, keep timelapse archive) and "Delete trip…" (trash
 * everything). Hides "Export clip…" and "Delete originals…" when the
 * trip is already archive-only since there are no source files.
 */
export function TripActionsMenu({ trip, variant = "kebab" }: Props) {
  const [open, setOpen] = useState(false);
  const [deleting, setDeleting] = useState<"originals" | "trips" | null>(null);
  const [showExport, setShowExport] = useState(false);
  // Below the button, or above it when the row sits near the bottom of the
  // window (decided on open from the button's measured position).
  const [place, setPlace] = useState<CSSProperties>({});
  const menuRef = useRef<HTMLDivElement>(null);
  const buttonRef = useRef<HTMLButtonElement>(null);

  // Close popover on outside click. Pointerdown so it races ahead of
  // re-renders triggered by inner clicks.
  useEffect(() => {
    if (!open) return;
    function onPointer(e: PointerEvent) {
      if (!menuRef.current) return;
      if (!(e.target instanceof Node)) return;
      if (menuRef.current.contains(e.target)) return;
      setOpen(false);
    }
    document.addEventListener("pointerdown", onPointer);
    return () => document.removeEventListener("pointerdown", onPointer);
  }, [open]);

  // Place the menu before paint so it never flashes in the wrong spot. It is
  // fixed to the window, because the trip list cuts off whatever sticks out of
  // it, and a short list has no room for the menu. ~180px covers the tallest
  // variant (three two-line items).
  useLayoutEffect(() => {
    if (!open) return;
    const rect = buttonRef.current?.getBoundingClientRect();
    if (!rect) return;
    const estimatedMenuHeight = 180;
    const spaceBelow = window.innerHeight - rect.bottom;
    const dropUp = spaceBelow < estimatedMenuHeight && rect.top > spaceBelow;
    setPlace({
      right: document.documentElement.clientWidth - rect.right,
      ...(dropUp
        ? { bottom: window.innerHeight - rect.top + 4 }
        : { top: rect.bottom + 4 }),
    });
    // It wouldn't move along with the button.
    const close = () => setOpen(false);
    const onScroll = (e: Event) => {
      if (e.target instanceof Node && e.target.contains(buttonRef.current)) close();
    };
    window.addEventListener("scroll", onScroll, true);
    window.addEventListener("resize", close);
    return () => {
      window.removeEventListener("scroll", onScroll, true);
      window.removeEventListener("resize", close);
    };
  }, [open]);

  const archive = trip.archiveOnly === true;

  return (
    <>
      <div ref={menuRef} className="relative inline-block">
        <button
          ref={buttonRef}
          onClick={(e) => {
            e.stopPropagation();
            setOpen((o) => !o);
          }}
          className={clsx(
            "flex items-center justify-center rounded text-neutral-400 hover:bg-neutral-700 hover:text-neutral-100",
            variant === "kebab" ? "h-6 w-6 text-base" : "h-7 w-7 text-base",
          )}
          aria-label="Trip actions"
          title="Trip actions"
        >
          ⋮
        </button>
        {open && (
          <div
            className="fixed z-20 min-w-[12rem] rounded-md border border-neutral-700 bg-neutral-900 py-1 shadow-lg"
            style={place}
            onClick={(e) => e.stopPropagation()}
          >
            {!archive && (
              <button
                onClick={() => {
                  setOpen(false);
                  setShowExport(true);
                }}
                className="block w-full px-3 py-1.5 text-left text-sm text-neutral-200 hover:bg-neutral-800"
              >
                Export clip…
                <div className="text-[11px] text-neutral-500">
                  All channels in one video
                </div>
              </button>
            )}
            {!archive && (
              <button
                onClick={() => {
                  setOpen(false);
                  setDeleting("originals");
                }}
                className="block w-full px-3 py-1.5 text-left text-sm text-neutral-200 hover:bg-neutral-800"
              >
                Delete originals…
                <div className="text-[11px] text-neutral-500">
                  Keep the timelapse archive
                </div>
              </button>
            )}
            <button
              onClick={() => {
                setOpen(false);
                setDeleting("trips");
              }}
              className="block w-full px-3 py-1.5 text-left text-sm text-red-300 hover:bg-neutral-800"
            >
              Delete trip…
              <div className="text-[11px] text-neutral-500">
                Originals and timelapse archive
              </div>
            </button>
          </div>
        )}
      </div>

      {/* Rendered on <body>: the trip list fades this menu out when the
          mouse isn't over the row, which would hide an open dialog too. */}
      {showExport &&
        createPortal(
          <ExportClipDialog trip={trip} onClose={() => setShowExport(false)} />,
          document.body,
        )}
      {deleting && (
        <ConfirmDeleteDialog
          kind={deleting}
          items={[{ trip, segments: trip.segments }]}
          onClose={() => setDeleting(null)}
        />
      )}
    </>
  );
}
