#!/usr/bin/env node
// Release script: bumps version across package.json and Cargo.toml,
// updates Cargo.lock, commits, tags, and pushes to origin.
//
// Usage:
//   npm run release patch      # 0.1.4 → 0.1.5
//   npm run release minor      # 0.1.4 → 0.2.0
//   npm run release major      # 0.1.4 → 1.0.0
//   npm run release 0.2.0-rc1  # explicit version
//
// Runs the macOS tests first, on your own Mac (see scripts/mac-test.sh), and
// then the import, delete, merge, export and update tests in the real app, if
// this computer has the footage for them. To release without them:
//   npm run release patch -- --skip-mac-tests --skip-app-tests

import { execSync } from "node:child_process";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

const here = dirname(fileURLToPath(import.meta.url));
const repo = join(here, "..");
const pkgPath = join(repo, "package.json");
const lockPath = join(repo, "package-lock.json");
const cargoPath = join(repo, "src-tauri", "Cargo.toml");

// ── Utilities ───────────────────────────────────────────────────────────────

function run(cmd, opts = {}) {
  return execSync(cmd, { cwd: repo, stdio: "pipe", encoding: "utf8", ...opts }).trim();
}

function runInherit(cmd) {
  return execSync(cmd, { cwd: repo, stdio: "inherit" });
}

function sleepSync(ms) {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
}

function runInheritWithRetry(cmd, { attempts = 3, delayMs = 1500 } = {}) {
  for (let i = 1; i <= attempts; i++) {
    try {
      return execSync(cmd, { cwd: repo, stdio: "inherit" });
    } catch (err) {
      if (i === attempts) throw err;
      console.log(
        `\x1b[33m!\x1b[0m \`${cmd}\` failed (attempt ${i}/${attempts}), retrying in ${delayMs}ms...`,
      );
      sleepSync(delayMs);
    }
  }
}

function bail(msg) {
  console.error(`\n\x1b[31mERROR:\x1b[0m ${msg}\n`);
  process.exit(1);
}

function info(msg) {
  console.log(`\x1b[36m→\x1b[0m ${msg}`);
}

function ok(msg) {
  console.log(`\x1b[32m✓\x1b[0m ${msg}`);
}

function bumpSemver(current, kind) {
  const [major, minor, patch] = current.split(/[-+]/)[0].split(".").map(Number);
  switch (kind) {
    case "major":
      return `${major + 1}.0.0`;
    case "minor":
      return `${major}.${minor + 1}.0`;
    case "patch":
      return `${major}.${minor}.${patch + 1}`;
    default:
      bail(`unknown bump kind: ${kind}`);
  }
}

function isValidSemver(v) {
  return /^\d+\.\d+\.\d+(-[a-zA-Z0-9.]+)?(\+[a-zA-Z0-9.]+)?$/.test(v);
}

// ── Prechecks ───────────────────────────────────────────────────────────────

const args = process.argv.slice(2);
const skipMacTests = args.includes("--skip-mac-tests");
const skipAppTests = args.includes("--skip-app-tests");
const [arg, ...extra] = args.filter(
  (a) => a !== "--skip-mac-tests" && a !== "--skip-app-tests",
);
if (!arg || arg.startsWith("-") || extra.length > 0) {
  bail("usage: npm run release <patch|minor|major|X.Y.Z> [-- --skip-mac-tests --skip-app-tests]");
}

info("Checking working tree is clean...");
const status = run("git status --porcelain");
if (status) {
  bail(
    "Working tree is not clean. Commit or stash changes before releasing.\n" +
      status,
  );
}

info("Checking current branch...");
const branch = run("git rev-parse --abbrev-ref HEAD");
if (branch !== "main") {
  bail(`Must be on 'main' branch to release. Currently on '${branch}'.`);
}

info("Checking remote 'origin' exists...");
try {
  run("git remote get-url origin");
} catch {
  bail("No git remote named 'origin' is configured.");
}

// ── Compute new version ─────────────────────────────────────────────────────

const pkg = JSON.parse(readFileSync(pkgPath, "utf8"));
const currentVersion = pkg.version;
info(`Current version: ${currentVersion}`);

let newVersion;
if (arg === "patch" || arg === "minor" || arg === "major") {
  newVersion = bumpSemver(currentVersion, arg);
} else {
  if (!isValidSemver(arg)) {
    bail(`'${arg}' is not a valid semver version (e.g. 1.2.3 or 1.2.3-rc1).`);
  }
  newVersion = arg;
}

info(`New version:     ${newVersion}`);

// ── macOS tests ─────────────────────────────────────────────────────────────

// CI has no Mac, so this is the last chance to catch a break there.
if (skipMacTests) {
  console.log("\x1b[33m!\x1b[0m Skipping the macOS tests.");
} else {
  // The Mac gets the code from GitHub, so it can only test what's pushed.
  run("git fetch --quiet origin main");
  const head = run("git rev-parse HEAD");
  if (head !== run("git rev-parse FETCH_HEAD")) {
    bail("'main' differs from origin/main. Pull or push first, so the macOS tests check what you're releasing.");
  }
  info("Running the macOS tests (about two minutes)...");
  try {
    runInherit(`bash scripts/mac-test.sh ${head}`);
  } catch {
    bail(
      "The macOS tests didn't pass (see above). Nothing was changed.\n" +
        "To release without them: npm run release <version> -- --skip-mac-tests",
    );
  }
  ok("macOS tests passed");
}

// ── Tests in the real app ───────────────────────────────────────────────────

const footage =
  process.env.TRIPVIEWER_TEST_DATA || "/mnt/storage/tripviewer-test-data";
if (skipAppTests || process.platform !== "linux" || !existsSync(footage)) {
  const why = skipAppTests ? "" : " They need Linux and the private test footage.";
  console.log(`\x1b[33m!\x1b[0m Skipping the tests in the real app.${why}`);
} else {
  info("Testing imports, deletes, merges, exports and updates in the real app...");
  try {
    runInherit("python3 scripts/library-test.py");
    runInherit("python3 scripts/update-test.py");
  } catch {
    bail(
      "The tests in the real app didn't pass (see above). Nothing was changed.\n" +
        "To release without them: npm run release <version> -- --skip-app-tests",
    );
  }
  ok("Tests in the real app passed");
}
console.log(
  "\x1b[33m!\x1b[0m Not run here: scripts/playback-test.py and trying the finished files. See TESTING.md.",
);

// ── Update files ────────────────────────────────────────────────────────────

info("Updating package.json...");
pkg.version = newVersion;
writeFileSync(pkgPath, JSON.stringify(pkg, null, 2) + "\n");

info("Updating package-lock.json...");
const lock = JSON.parse(readFileSync(lockPath, "utf8"));
lock.version = newVersion;
if (lock.packages && lock.packages[""]) {
  lock.packages[""].version = newVersion;
}
writeFileSync(lockPath, JSON.stringify(lock, null, 2) + "\n");

info("Updating src-tauri/Cargo.toml...");
const cargo = readFileSync(cargoPath, "utf8");
// Match `version = "..."` in the [package] section. Cargo.toml has a
// strict format, so a simple line-based replace is safe here.
const cargoNew = cargo.replace(
  /^version\s*=\s*"[^"]+"/m,
  `version = "${newVersion}"`,
);
if (cargoNew === cargo) {
  bail("Failed to update version in Cargo.toml — regex didn't match.");
}
writeFileSync(cargoPath, cargoNew);

info("Updating Cargo.lock via cargo check...");
try {
  execSync("cargo check --manifest-path src-tauri/Cargo.toml --quiet", {
    cwd: repo,
    stdio: "inherit",
  });
} catch {
  bail("cargo check failed — fix compilation errors before releasing.");
}

// ── Commit ──────────────────────────────────────────────────────────────────

info("Staging version files...");
run("git add package.json package-lock.json src-tauri/Cargo.toml src-tauri/Cargo.lock");

info(`Committing: Bump version to ${newVersion}`);
run(`git commit -m "Bump version to ${newVersion}"`);

// ── Tag ─────────────────────────────────────────────────────────────────────

const tag = `v${newVersion}`;
info(`Tagging: ${tag}`);
run(`git tag -a ${tag} -m "Release ${newVersion}"`);

// ── Push ────────────────────────────────────────────────────────────────────

info("Pushing commit and tag to origin (with retry)...");
try {
  runInheritWithRetry("git push origin main");
  runInheritWithRetry(`git push origin ${tag}`);
} catch {
  bail(
    `Push failed after retries. Commit and tag are local — resume with:\n` +
      `  git push origin main && git push origin ${tag}`,
  );
}

ok(`Released ${tag}`);
console.log(
  `\nGitHub Actions will build and create a draft release.\nReview and publish at: https://github.com/chrisl8/trip-viewer/releases`,
);
