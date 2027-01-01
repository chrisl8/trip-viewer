import { expect, test } from "vitest";
import { positionOriginalMedia } from "./positionOriginalMedia";

function channel() {
  const media = {
    src: "new.mp4",
    currentSrc: "old.mp4",
    readyState: 2,
    seeking: false,
    duration: 60,
    currentTime: 0,
    error: null as MediaError | null,
  };
  return { media, video: media as unknown as HTMLVideoElement };
}

test("positions each new clip from metadata and waits for the requested frame", () => {
  const positions = new Map<HTMLVideoElement, number>();
  const front = channel();
  const rear = channel();
  expect(positionOriginalMedia(front.video, 42, positions)).toBe(false);
  expect(front.media.currentTime).toBe(0);
  Object.assign(front.media, { currentSrc: "new.mp4", readyState: 1 });
  expect(positionOriginalMedia(front.video, 42, positions)).toBe(false);
  expect(front.media.currentTime).toBe(42);
  expect(positionOriginalMedia(rear.video, 42, positions)).toBe(false);
  Object.assign(front.media, { readyState: 2, seeking: true });
  expect(positionOriginalMedia(front.video, 42, positions)).toBe(false);
  front.media.seeking = false;
  expect(positionOriginalMedia(front.video, 42, positions)).toBe(true);
});

test("replaces a pending seek and clamps short channels independently", () => {
  const positions = new Map<HTMLVideoElement, number>();
  const rear = channel();
  Object.assign(rear.media, { currentSrc: "new.mp4", duration: 30 });
  expect(positionOriginalMedia(rear.video, 42, positions)).toBe(false);
  expect(rear.media.currentTime).toBe(30);
  expect(positionOriginalMedia(rear.video, 12, positions)).toBe(false);
  expect(rear.media.currentTime).toBe(12);
  rear.media.currentTime = 12.001;
  expect(positionOriginalMedia(rear.video, 12, positions)).toBe(true);
  expect(rear.media.currentTime).toBe(12.001);
});

test("does not wait for a clip that failed to load", () => {
  const rear = channel();
  Object.assign(rear.media, { readyState: 0, error: { code: 4 } });
  expect(positionOriginalMedia(rear.video, 42, new Map())).toBe(true);
  expect(rear.media.currentTime).toBe(0);
});
