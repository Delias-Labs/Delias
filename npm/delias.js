#!/usr/bin/env node
// Runs the Delias binary, and places it first where it is missing or older
// than this package. It goes to ~/.local/bin and not into the package: hooks
// record its path, and the folder that npx runs a package from is temporary.
'use strict';

const { spawnSync } = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { version } = require('./package.json');

// Asked by another run of this script, below, what it is.
if (process.env.DELIAS_NPM_PROBE) {
  console.log('delias.js');
  process.exit(0);
}

let dir = process.env.DELIAS_BIN_DIR || path.join(os.homedir(), '.local', 'bin');
let has = probe(dir);
// Where a package manager puts its commands into that folder, the one there
// starts this script: running it would run it again, without end.
if (has === 'delias.js') {
  dir = path.join(process.env.DELIAS_HOME || path.join(os.homedir(), '.delias'), 'bin');
  has = probe(dir);
}
if (!has || older(has, version)) {
  const windows = process.platform === 'win32';
  // Not by its bare name, which Windows looks for in the working folder first.
  const powershell = `${process.env.SystemRoot}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe`;
  // By its text and not as a file, which a company's rules may forbid to run.
  const [runner, ...script] = windows
    ? [powershell, '-NoProfile', '-ExecutionPolicy', 'Bypass', '-Command', 'iex ([Console]::In.ReadToEnd())']
    : ['sh', path.join(__dirname, 'install.sh')];
  const installer = spawnSync(runner, script, {
    input: windows ? fs.readFileSync(path.join(__dirname, 'install.ps1')) : '',
    // Its words go to stderr: whoever runs a command reads the answer on stdout.
    stdio: ['pipe', 2, 2],
    env: {
      ...process.env,
      DELIAS_BIN_DIR: dir,
      DELIAS_VERSION: `v${version}`,
      DELIAS_SKIP_INSTALL: '1',
      // Settings of the user's own that would point it at another release.
      DELIAS_BASE_URL: undefined,
      DELIAS_REPO: undefined,
    },
  });
  if (installer.error) console.error(`error: ${installer.error.message}`);
  // Without a network, an older one is better than none.
  if (installer.status !== 0 && !has) process.exit(1);
}

const env = { ...process.env, DELIAS_NPM_PID: String(process.pid) };
const ran = spawnSync(path.join(dir, 'delias'), process.argv.slice(2), { stdio: 'inherit', env });
if (ran.error) console.error(`error: ${ran.error.message}`);
process.exit(ran.status ?? 1);

// The version of the binary in this folder, if there is one.
function probe(folder) {
  const env = { ...process.env, DELIAS_NPM_PROBE: '1' };
  const ran = spawnSync(path.join(folder, 'delias'), ['--version'], { encoding: 'utf8', env });
  return ran.status === 0 ? ran.stdout.trim().split(' ').pop() : undefined;
}

function older(a, b) {
  const [x, y] = [a, b].map((v) => v.split('.').map(Number));
  const at = x.findIndex((n, i) => n !== y[i]);
  return at >= 0 && x[at] < y[at];
}
