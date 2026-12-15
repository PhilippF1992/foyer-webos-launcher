import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import fs from 'node:fs/promises';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import test from 'node:test';

const root = path.resolve(import.meta.dirname, '..');

async function fixture(t) {
  const scratch = path.join(root, '.build');
  await fs.mkdir(scratch, { recursive: true });
  const directory = await fs.mkdtemp(path.join(scratch, 'repository-test-'));
  t.after(() => fs.rm(directory, { recursive: true, force: true }));
  const copy = async (filename) => {
    await fs.mkdir(path.dirname(path.join(directory, filename)), { recursive: true });
    await fs.copyFile(path.join(root, filename), path.join(directory, filename));
  };
  for (const filename of [
    'appinfo.json',
    'package.json',
    'extras/player/app/appinfo.json',
    'assets/homebrew-description.html',
    'assets/player-description.html',
  ]) {
    await copy(filename);
  }
  const app = JSON.parse(await fs.readFile(path.join(directory, 'appinfo.json'), 'utf8'));
  const player = JSON.parse(
    await fs.readFile(path.join(directory, 'extras/player/app/appinfo.json'), 'utf8'),
  );
  const files = {
    app: `${app.id}_${app.version}_arm.ipk`,
    player: `${player.id}_${player.version}_all.ipk`,
  };
  await fs.mkdir(path.join(directory, 'dist'));
  await fs.mkdir(path.join(directory, '.build/package'), { recursive: true });
  await fs.writeFile(path.join(directory, 'dist', files.app), 'fake app ipk\n');
  await fs.writeFile(path.join(directory, 'dist', files.player), 'fake player ipk, longer\n');
  await fs.writeFile(path.join(directory, '.build/package', app.largeIcon), 'icon');
  return { directory, app, player, files };
}

function generate(directory, env = {}) {
  const clean = { ...process.env };
  for (const name of [
    'GITHUB_REPOSITORY',
    'GITHUB_REF_TYPE',
    'GITHUB_REF_NAME',
    'RELEASE_TAG',
    'FEED_TAG',
  ]) {
    delete clean[name];
  }
  return spawnSync('node', [path.join(root, 'tools/repository.mjs')], {
    encoding: 'utf8',
    env: { ...clean, REPOSITORY_ROOT: directory, ...env },
  });
}

const readFeed = async (directory) =>
  JSON.parse(await fs.readFile(path.join(directory, 'dist/repo.json'), 'utf8'));

test('feed URLs are pinned to the release tag while the icon stays on main', async (t) => {
  const { directory, app, player, files } = await fixture(t);
  const result = generate(directory);
  assert.equal(result.status, 0, `${result.stdout}\n${result.stderr}`);
  const base = `https://github.com/PhilippF1992/foyer-webos-launcher/releases/download/v${app.version}`;
  const feed = await readFeed(directory);
  const [foyer, companion] = feed.packages;
  assert.equal(foyer.id, app.id);
  assert.equal(companion.id, player.id);
  assert.equal(foyer.manifest.ipkUrl, `${base}/${files.app}`);
  assert.equal(foyer.fullDescriptionUrl, `${base}/description.html`);
  assert.equal(companion.manifest.ipkUrl, `${base}/${files.player}`);
  assert.equal(companion.fullDescriptionUrl, `${base}/player-description.html`);
  assert.equal(
    foyer.iconUri,
    'https://raw.githubusercontent.com/PhilippF1992/foyer-webos-launcher/main/assets/app-icon-large.png',
  );
  assert.equal(foyer.manifest.iconUri, foyer.iconUri);
  assert.doesNotMatch(JSON.stringify(feed), /releases\/latest/);
});

test('feed hashes and sizes match the packaged IPK files', async (t) => {
  const { directory, files } = await fixture(t);
  assert.equal(generate(directory).status, 0);
  const feed = await readFeed(directory);
  for (const [index, filename] of [files.app, files.player].entries()) {
    const bytes = await fs.readFile(path.join(directory, 'dist', filename));
    const { manifest } = feed.packages[index];
    assert.equal(manifest.ipkHash.sha256, createHash('sha256').update(bytes).digest('hex'));
    assert.equal(manifest.ipkSize, bytes.length);
    const written = JSON.parse(
      await fs.readFile(path.join(directory, 'dist', `${manifest.id}.manifest.json`), 'utf8'),
    );
    assert.deepEqual(written, manifest);
  }
});

test('GITHUB_REPOSITORY overrides the default repository and bad names are rejected', async (t) => {
  const { directory, app } = await fixture(t);
  assert.equal(generate(directory, { GITHUB_REPOSITORY: 'someone/fork-test' }).status, 0);
  const feed = await readFeed(directory);
  const base = `https://github.com/someone/fork-test/releases/download/v${app.version}`;
  assert.ok(feed.packages[0].manifest.ipkUrl.startsWith(`${base}/`));
  assert.equal(feed.packages[0].fullDescriptionUrl, `${base}/description.html`);
  assert.equal(feed.packages[0].manifest.sourceUrl, 'https://github.com/someone/fork-test');
  const rejected = generate(directory, { GITHUB_REPOSITORY: 'not a repository' });
  assert.notEqual(rejected.status, 0);
  assert.match(rejected.stderr, /Invalid GitHub repository name/);
});

test('a release tag that does not match the packaged version is rejected', async (t) => {
  const { directory } = await fixture(t);
  const result = generate(directory, { RELEASE_TAG: 'v9.9.9' });
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /Release tag must be v/);
});

test('FEED_TAG pins the feed to the rolling release candidate', async (t) => {
  const { directory, app, files } = await fixture(t);
  const result = generate(directory, { FEED_TAG: 'rc' });
  assert.equal(result.status, 0, `${result.stdout}\n${result.stderr}`);
  const feed = await readFeed(directory);
  const base = 'https://github.com/PhilippF1992/foyer-webos-launcher/releases/download/rc';
  assert.equal(feed.packages[0].manifest.ipkUrl, `${base}/${files.app}`);
  assert.equal(feed.packages[0].fullDescriptionUrl, `${base}/description.html`);
  assert.equal(feed.packages[0].manifest.version, app.version);
  assert.notEqual(generate(directory, { FEED_TAG: 'rc/../x' }).status, 0);
});
