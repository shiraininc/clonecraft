#!/usr/bin/env node
// npm launcher: picks the prebuilt static clonecraft binary for this machine
// and execs it with all arguments intact. Part of the shiraininc/clonecraft package.
'use strict';

const { spawn } = require('child_process');
const os = require('os');
const fs = require('fs');
const path = require('path');

const arch = os.arch() === 'arm64' ? 'aarch64' : os.arch() === 'x64' ? 'x86_64' : null;
if (process.platform !== 'linux' || !arch) {
    console.error(`clonecraft: unsupported platform ${process.platform}/${os.arch()} (need Linux on x64 or arm64).`);
    process.exit(1);
}

const bin = path.join(__dirname, '..', 'dist', `clonecraft-linux-${arch}`);
if (!fs.existsSync(bin)) {
    console.error(`clonecraft: prebuilt binary missing at ${bin} (package install damaged?).`);
    process.exit(1);
}

const child = spawn(bin, process.argv.slice(2), { stdio: 'inherit' });
child.on('error', (err) => {
    console.error(`clonecraft: failed to launch: ${err.message}`);
    process.exit(1);
});
child.on('exit', (code, sig) => {
    if (sig) {
        process.kill(process.pid, sig);
    } else {
        process.exit(code == null ? 1 : code);
    }
});
