import { useEffect, useState } from "react";
import { type TripCoverage, tripTimelapseCoverage } from "../../ipc/timelapse";
import { describeMissing } from "./timelapseCoverage";

export interface DeleteGuard {
  /** Null while checking, or if the check failed. */
  coverage: TripCoverage[] | null;
  incomplete: TripCoverage[];
  error: string | null;
  /** The user ticked "delete anyway". */
  accepted: boolean;
  setAccepted: (accepted: boolean) => void;
  /** Originals must not be deleted (yet). */
  blocked: boolean;
}

/**
 * Checks whether these trips' timelapses are complete before their
 * originals are deleted. Any gap blocks until the user accepts it. The
 * backend enforces the same rule; this makes it visible up front.
 */
export function useDeleteGuard(tripIds: string[]): DeleteGuard {
  const key = [...tripIds].sort().join("|");
  const [coverage, setCoverage] = useState<TripCoverage[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [accepted, setAccepted] = useState(false);

  useEffect(() => {
    let active = true;
    setCoverage(null);
    setError(null);
    setAccepted(false);
    tripTimelapseCoverage(key ? key.split("|") : [])
      .then((c) => active && setCoverage(c))
      .catch((e) => active && setError(String(e)));
    return () => {
      active = false;
    };
  }, [key]);

  const incomplete = coverage?.filter((c) => c.missing.length > 0) ?? [];
  return {
    coverage,
    incomplete,
    error,
    accepted,
    setAccepted,
    blocked: coverage === null || (incomplete.length > 0 && !accepted),
  };
}

/** What would be lost, plus the override checkbox. */
export function DeleteGuardNotice({ guard }: { guard: DeleteGuard }) {
  const { coverage, incomplete, error, accepted, setAccepted } = guard;
  if (error) {
    return (
      <p className="mt-2 rounded-md bg-red-950 px-2 py-1 text-xs text-red-300">
        Couldn&apos;t check this footage&apos;s timelapses, so nothing can be
        deleted: {error}
      </p>
    );
  }
  if (!coverage) {
    return (
      <p className="mt-2 text-xs text-neutral-500">Checking timelapses…</p>
    );
  }
  if (coverage.length === 0) return null;
  if (incomplete.length === 0) {
    return (
      <p className="mt-2 rounded-md bg-emerald-950 px-2 py-1 text-xs text-emerald-300">
        {coverage.length === 1
          ? `All ${coverage[0].expected} timelapses are finished. They will be kept and stay playable.`
          : "Every timelapse for these trips is finished. They will be kept and stay playable."}
      </p>
    );
  }
  return (
    <div className="mt-2 rounded-md bg-red-950 px-2 py-2 text-xs text-red-200">
      {coverage.length === 1 ? (
        <>
          <p className="font-semibold">
            {incomplete[0].missing.length} of {incomplete[0].expected}{" "}
            timelapses are missing or out of date:
          </p>
          <ul className="mt-1 list-disc pl-4">
            {describeMissing(incomplete[0]).map((line) => (
              <li key={line}>{line}</li>
            ))}
          </ul>
        </>
      ) : (
        <p className="font-semibold">
          {incomplete.length} of {coverage.length} trips have missing or
          out-of-date timelapses.
        </p>
      )}
      <p className="mt-1">
        {incomplete.some((c) => c.missing.some((m) => m.outdated)) &&
          "Rebuilding the timelapses usually adds the footage they lack. "}
        Once the trash is emptied, that footage can&apos;t be recovered.
      </p>
      <label className="mt-2 flex cursor-pointer items-start gap-2">
        <input
          type="checkbox"
          checked={accepted}
          onChange={(e) => setAccepted(e.target.checked)}
          className="mt-0.5"
        />
        <span>Delete anyway. I accept losing this footage.</span>
      </label>
    </div>
  );
}
