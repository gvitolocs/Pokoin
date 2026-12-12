import assert from 'node:assert/strict';
import test from 'node:test';
import { spawnSync } from 'node:child_process';
import { chmodSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const SCRIPT_PATH = fileURLToPath(new URL('./nezopt-k3s.sh', import.meta.url));
const SCRIPT = readFileSync(new URL('./nezopt-k3s.sh', import.meta.url), 'utf8');
const MARKER = 'made-up-marker-7391';

// The same read-out-of-the-script technique as nezopt-k3s-roll.test.js: the function's lines,
// from its opening line to the closing line.
function functionSource(name) {
  const lines = SCRIPT.split('\n');
  const start = lines.findIndex((line) => line === `${name}() {`);
  assert.ok(start >= 0, `the script holds ${name}`);
  const end = lines.findIndex((line, index) => index > start && line === '}');
  assert.ok(end > start, `${name} has a closing line`);
  return lines.slice(start, end + 1).join('\n');
}

const READER = `${functionSource('envfile_rows')}\nenvfile_rows`;

function read(input) {
  return spawnSync('bash', ['-c', READER], { input });
}

function rows(input) {
  const result = read(input);
  assert.equal(result.status, 0, `the reader read the text: ${result.stderr.toString()}`);
  return result.stdout.toString('utf8').split('\0').filter((row) => row !== '');
}

function shape(lines) {
  return rows(lines.join('\n'));
}

// Every stop case: nothing on stdout, exactly one line on stderr with the line's number, and the
// marker word that sits in the unreadable line and in the setting before it never reaches stderr.
function stops(input, number) {
  const result = read(input);
  assert.equal(result.status, 3, `the reader stops on the text: ${result.stderr.toString()}`);
  assert.equal(result.stdout.length, 0, 'the reader writes nothing to stdout');
  const stderr = result.stderr.toString('utf8');
  assert.equal(stderr, `envfile_rows: line ${number} cannot be read for certain\n`);
  assert.ok(!stderr.includes(MARKER), 'the line never reaches stderr');
}

test('an apostrophe inside an unquoted value stays and the settings after it are still read', () => {
  assert.deepEqual(shape([
    'PHT_A=don\'t stop',
    'PHT_B=made-up-second',
    'PHT_C=made-up-third',
  ]), ['PHT_A=don\'t stop', 'PHT_B=made-up-second', 'PHT_C=made-up-third']);
});

test('double quotes inside an unquoted value stay', () => {
  assert.deepEqual(shape(['PHT_A={"a":"b"}', 'PHT_B=made-up"tail']),
    ['PHT_A={"a":"b"}', 'PHT_B=made-up"tail']);
});

test('inside double quotes a backslash stays before an ordinary character and goes before a quote, a backslash, a backtick and a dollar sign', () => {
  assert.deepEqual(shape([
    'PHT_A="one\\ntwo"',
    'PHT_B="a\\.b"',
    'PHT_C="q\\"b\\\\c\\`d\\$e"',
  ]), ['PHT_A=one\\ntwo', 'PHT_B=a\\.b', 'PHT_C=q"b\\c`d$e']);
});

test('spaces at the end stay inside quotes and go outside them', () => {
  assert.deepEqual(shape([
    'PHT_A="end  "',
    'PHT_B=\'keep  \'',
    'PHT_C=tail  ',
    'PHT_D=   ',
  ]), ['PHT_A=end  ', 'PHT_B=keep  ', 'PHT_C=tail', 'PHT_D=']);
});

test('a backslash at the end of an unquoted line joins the next line', () => {
  assert.deepEqual(shape(['PHT_A=made-up-one\\', 'two', 'PHT_B=made-up-three']),
    ['PHT_A=made-up-onetwo', 'PHT_B=made-up-three']);
});

test('a quoted value may run over several lines', () => {
  assert.deepEqual(shape([
    'PHT_A=\'single',
    'made-up\'',
    'PHT_B="double',
    'made-up"',
    'PHT_C=made-up-after',
  ]), ['PHT_A=single\nmade-up', 'PHT_B=double\nmade-up', 'PHT_C=made-up-after']);
});

test('quoted pieces next to each other are joined', () => {
  assert.deepEqual(shape([
    'PHT_A="a" \'b\' "c"',
    'PHT_B="one" \'two\'',
    'PHT_C="end  " "tail"',
  ]), ['PHT_A=abc', 'PHT_B=onetwo', 'PHT_C=end  tail']);
});

test('comments, empty lines and a line ending in a carriage return', () => {
  assert.deepEqual(shape([
    '# a made-up comment',
    '',
    'PHT_A=made-up-one',
    'PHT_B=made-up-two\r',
    '',
    '; another made-up comment',
    'PHT_C=made-up-three',
  ]), ['PHT_A=made-up-one', 'PHT_B=made-up-two', 'PHT_C=made-up-three']);
});

test('an empty value is a row', () => {
  assert.deepEqual(shape(['PHT_A=', 'PHT_B=made-up-after']), ['PHT_A=', 'PHT_B=made-up-after']);
});

test('a key that comes twice gives two rows', () => {
  assert.deepEqual(shape(['PHT_A=made-up-first', 'PHT_A=made-up-second']),
    ['PHT_A=made-up-first', 'PHT_A=made-up-second']);
});

test('a line end inside double quotes keeps every character', () => {
  assert.deepEqual(shape(['PHT_A="cr\r\nlf"']), ['PHT_A=cr\r\nlf']);
});

test('an escaped space at the end of unquoted text stays', () => {
  assert.deepEqual(shape(['PHT_O=esc-space\\ ']), ['PHT_O=esc-space ']);
});

test('spaces around a joining backslash stay', () => {
  assert.deepEqual(shape(['PHT_X=tail  \\', '  b']), ['PHT_X=tail    b']);
});

test('a join at the end of an unquoted line keeps the spaces before the backslash', () => {
  assert.deepEqual(shape(['PHT_A=made-up-one  \\', '', 'PHT_B=made-up-after']),
    ['PHT_A=made-up-one  ', 'PHT_B=made-up-after']);
  assert.deepEqual(shape(['PHT_A=made-up-one  \\', '   ', 'PHT_B=made-up-after']),
    ['PHT_A=made-up-one  ', 'PHT_B=made-up-after']);
  assert.deepEqual(shape(['PHT_A=made-up-one  \\', '']), ['PHT_A=made-up-one  ']);
});

test('spaces around the equals sign and at the start of a line are not part of the key', () => {
  assert.deepEqual(shape(['PHT_P =spaced-key', '  PHT_Q=indented']),
    ['PHT_P=spaced-key', 'PHT_Q=indented']);
});

test('a hash inside a value is not a comment', () => {
  assert.deepEqual(shape(['PHT_Y=val # trailing']), ['PHT_Y=val # trailing']);
});

test('nothing is expanded in a value', () => {
  assert.deepEqual(shape(['PHT_S=bare$dollar ${HOME} %h']), ['PHT_S=bare$dollar ${HOME} %h']);
});

test('text after a closing quote is unquoted', () => {
  assert.deepEqual(shape(['PHT_T="quoted"then unquoted "x"']), ['PHT_T=quotedthen unquoted "x"']);
});

test('a second equals sign is part of the value', () => {
  assert.deepEqual(shape(['PHT_Z=a=b=c']), ['PHT_Z=a=b=c']);
});

test('a line with no equals sign stops', () => {
  stops([
    `PHT_A=made-up-before-${MARKER}`,
    `made-up-no-equals-${MARKER}`,
    'PHT_B=made-up-after',
  ].join('\n'), 2);
});

test('a key that is not valid stops', () => {
  stops([`PHT_A=made-up-before-${MARKER}`, `9late=made-up-${MARKER}`].join('\n'), 2);
  stops([`PHT_A=made-up-before-${MARKER}`, `export PHT_B=made-up-${MARKER}`].join('\n'), 2);
});

test('a quoted piece that is not closed stops', () => {
  stops([`PHT_A=made-up-before-${MARKER}`, `PHT_B="made-up-${MARKER}`].join('\n'), 2);
  stops([`PHT_A=made-up-before-${MARKER}`, `PHT_B='made-up-${MARKER}`].join('\n'), 2);
});

test('a quoted piece that opens on the first line and never closes stops on that line', () => {
  stops([
    `PHT_A="made-up-${MARKER}`,
    `PHT_B=made-up-${MARKER}`,
    `PHT_C=made-up-${MARKER}`,
  ].join('\n'), 1);
});

test('a backslash as the very last character of the text stops', () => {
  stops(`PHT_A=made-up-before-${MARKER}\nPHT_B=made-up-${MARKER}\\`, 2);
});

test('a backslash directly before a carriage return stops', () => {
  stops([
    `PHT_A=made-up-before-${MARKER}`,
    `PHT_B=made-up-${MARKER}\\\r`,
    'PHT_C=made-up-after',
  ].join('\n'), 2);
});

test('a backslash directly before a carriage return inside double quotes stops', () => {
  stops([
    `PHT_A=made-up-before-${MARKER}`,
    `PHT_B="made-up-${MARKER}\\\r`,
    'PHT_C=made-up-after',
  ].join('\n'), 2);
});

test('a comment line whose last character is a backslash stops', () => {
  stops([`PHT_A=made-up-before-${MARKER}`, `# made-up-${MARKER}\\`].join('\n'), 2);
});

test('a NUL character stops', () => {
  stops(Buffer.from(`PHT_A=made-up-before-${MARKER}\nPHT_B=made-up-${MARKER}\u0000tail\n`, 'utf8'), 2);
});

test('text that is not valid UTF-8 stops', () => {
  stops(Buffer.from(`PHT_A=made-up-before-${MARKER}\nPHT_B=made-up-${MARKER}\xff\n`, 'latin1'), 2);
});

test('three empty lines before a character that cannot be read still stop on that line', () => {
  stops(Buffer.from(`PHT_A=made-up-before-${MARKER}\n\n\n\nPHT_B=made-up-${MARKER}\xff\n`, 'latin1'), 5);
  stops(Buffer.from(`PHT_A=made-up-before-${MARKER}\n\n\n\nPHT_B=made-up-${MARKER}\u0000\n`, 'utf8'), 5);
});

// One made-up file with every shape above, read by systemd and by the reader, compared.
const SHAPES = [
  '# a made-up comment',
  'PHT_A=don\'t stop',
  'PHT_B={"a":"b"}',
  'PHT_C="one\\ntwo"',
  'PHT_D="a\\.b"',
  'PHT_E="q\\"b\\\\c\\`d\\$e"',
  'PHT_F="end  "',
  'PHT_G=tail  ',
  'PHT_H=join\\',
  'ed',
  'PHT_I=\'single',
  '\'made-up\'',
  'PHT_J="double',
  'made-up"',
  'PHT_K="a" \'b\' "c"',
  'PHT_L=',
  '; another made-up comment',
  'PHT_M=made-up-first',
  'PHT_M=made-up-second',
  'PHT_N=made-up-two\r',
  'PHT_U=made-up-join  \\',
  '',
  'PHT_O=esc-space\\ ',
  'PHT_P =spaced-key',
  '  PHT_Q=indented',
  'PHT_R="cr\r\nlf"',
  'PHT_S=bare$dollar ${HOME} %h',
  'PHT_T="quoted"then unquoted "x"',
  'PHT_X=tail  \\',
  '  b',
  'PHT_Y=val # trailing',
  'PHT_Z=a=b=c',
];

// A line end inside a value is shown as <CR> or <LF>, so a failure message can be read.
function visible(row) {
  return row.split('\r').join('<CR>').split('\n').join('<LF>');
}

test('systemd reads the made-up file to the same rows', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'made-up-envfile-'));
  try {
    const file = join(dir, 'made-up-api.env');
    writeFileSync(file, `${SHAPES.join('\n')}\n`, { mode: 0o600 });
    chmodSync(file, 0o600);
    const probe = spawnSync('systemd-run',
      ['--user', '--wait', '--pipe', '--quiet', '--collect', '/usr/bin/true']);
    if (probe.error || probe.status !== 0) {
      t.skip('no user systemd here');
      return;
    }
    const run = spawnSync('systemd-run', [
      '--user', '--wait', '--pipe', '--quiet', '--collect',
      '-p', `EnvironmentFile=${file}`, '/usr/bin/env', '-0',
    ]);
    assert.equal(run.status, 0, `systemd-run exited ${run.status}`);
    const systemd = run.stdout.toString('utf8').split('\0')
      .filter((row) => row.startsWith('PHT_')).map(visible).sort();
    // A key that comes twice keeps its last row here, as systemd keeps it.
    const last = new Map();
    for (const row of rows(readFileSync(file))) {
      last.set(row.slice(0, row.indexOf('=')), row);
    }
    assert.deepEqual([...last.values()].map(visible).sort(), systemd);
    const compared = systemd.length;
    t.diagnostic(`compared ${compared} rows`);
    assert.notEqual(compared, 0, 'systemd returned no row');
    assert.equal(compared, last.size, `systemd returned ${compared} rows for ${last.size} keys`);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

// The stand-ins: a $base/bin on PATH, the way missing-images-driver.test.sh does it.
function stubBin(dir, settingsFile, procFile) {
  const bin = join(dir, 'bin');
  mkdirSync(bin, { recursive: true });
  const log = join(dir, 'calls.log');
  writeFileSync(join(bin, 'ssh'), String.raw`#!/bin/sh
printf '%s\n' "ssh $*" >>"$STUB_LOG"
case "$*" in
  */proc/*) cat "$STUB_PROC_FILE" ;;
  *) cat "$STUB_FILE" ;;
esac
`, { mode: 0o755 });
  writeFileSync(join(bin, 'docker'), String.raw`#!/bin/sh
printf '%s\n' "docker $*" >>"$STUB_LOG"
case "$1" in
  inspect) printf 'true\n' ;;
esac
exit 0
`, { mode: 0o755 });
  return { bin, log };
}

function runScript(command, dir, settingsFile, procFile) {
  const { bin, log } = stubBin(dir, settingsFile, procFile);
  // An empty made-up folder, so no run of the script under test looks at a real one.
  const roles = join(dir, 'roles');
  mkdirSync(roles, { recursive: true });
  const result = spawnSync('bash', [SCRIPT_PATH, command], {
    env: {
      ...process.env,
      PATH: `${bin}:${process.env.PATH}`,
      STUB_LOG: log,
      STUB_FILE: settingsFile,
      STUB_PROC_FILE: procFile,
      POKOIN_ENV_SOURCE: 'pi-file',
      PI_HOST: 'made-up-host',
      PI_ENV_FILE: settingsFile,
      POKOIN_OVERFLOW_HOME: dir,
      POKOIN_OVERFLOW_STATE: join(dir, 'state'),
      POKOIN_PG_ROLES_DIR: roles,
    },
  });
  return { result, log };
}

test('secret stops before any apply when the settings file cannot be read', () => {
  const dir = mkdtempSync(join(tmpdir(), 'made-up-secret-'));
  try {
    const settingsFile = join(dir, 'made-up-api.env');
    writeFileSync(settingsFile, `PHT_A=made-up-before-${MARKER}\n9late=made-up-${MARKER}\n`, { mode: 0o600 });
    const procFile = join(dir, 'made-up-environ');
    writeFileSync(procFile, `MADE_UP_KEY=made-up-value\u0000MADE_UP_OTHER=made-up-other\u0000`);
    const { result, log } = runScript('secret', dir, settingsFile, procFile);
    assert.notEqual(result.status, 0, 'secret ends non-zero');
    const calls = readFileSync(log, 'utf8');
    assert.ok(!calls.includes('apply'), 'no kubectl apply is recorded');
    const stdout = result.stdout.toString('utf8');
    assert.ok(!stdout.includes('apiVersion'), 'no manifest text is printed');
    assert.ok(result.stderr.toString('utf8').includes('env secret not built'), 'the existing wording');
    assert.ok(!stdout.includes(MARKER), 'the marker is not on stdout');
    assert.ok(!result.stderr.toString('utf8').includes(MARKER), 'the marker is not on stderr');
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('env-diff ends not compared when a side cannot be read', () => {
  const dir = mkdtempSync(join(tmpdir(), 'made-up-diff-'));
  try {
    const settingsFile = join(dir, 'made-up-api.env');
    writeFileSync(settingsFile, `PHT_A=made-up-before-${MARKER}\nPHT_B="made-up-${MARKER}\n`, { mode: 0o600 });
    const procFile = join(dir, 'made-up-environ');
    writeFileSync(procFile, `MADE_UP_KEY=made-up-value\u0000MADE_UP_OTHER=made-up-other\u0000`);
    const { result, log } = runScript('env-diff', dir, settingsFile, procFile);
    assert.notEqual(result.status, 0, 'env-diff ends non-zero');
    const stdout = result.stdout.toString('utf8');
    assert.ok(stdout.includes('env-diff: not compared'), 'it says so');
    assert.ok(!stdout.includes('only in the process:'), 'no list of differences');
    assert.ok(!stdout.includes(MARKER), 'the marker is not on stdout');
    assert.ok(!result.stderr.toString('utf8').includes(MARKER), 'the marker is not on stderr');
    assert.ok(readFileSync(log, 'utf8').includes('ssh '), 'both sides were read through ssh');
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
