import { expect, test } from 'bun:test';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
  forbiddenStrings,
  privateDependencies,
  privateNames,
  tbdExports,
} from './scan-private-api.mjs';

const script = new URL('./scan-private-api.mjs', import.meta.url).pathname;

test('private selector and class names are found; public and C++ names are not', () => {
  expect(
    privateNames([
      '_setIconLoadingDelegate:',
      '_pageForTesting',
      '_WKAutomationSession',
      'evaluateJavaScript:completionHandler:',
      'WKWebView',
      '_ZN3foo3barE',
      '__rust_alloc',
    ])
  ).toEqual(['_WKAutomationSession', '_pageForTesting', '_setIconLoadingDelegate:']);
});

test('UIWebView and private framework paths are forbidden strings', () => {
  expect(
    forbiddenStrings([
      'UIWebView',
      '/System/Library/PrivateFrameworks/WebKitLegacy.framework/WebKitLegacy',
      'WKWebView',
      'PrivateFrameworksNote',
    ])
  ).toEqual(['/System/Library/PrivateFrameworks/WebKitLegacy.framework/WebKitLegacy', 'UIWebView']);
});

test('only system frameworks and /usr/lib are admitted', () => {
  expect(
    privateDependencies([
      '/System/Library/Frameworks/WebKit.framework/WebKit',
      '/usr/lib/libSystem.B.dylib',
      '/System/Library/PrivateFrameworks/WebKitLegacy.framework/WebKitLegacy',
      '@rpath/Other.framework/Other',
    ])
  ).toEqual([
    '/System/Library/PrivateFrameworks/WebKitLegacy.framework/WebKitLegacy',
    '@rpath/Other.framework/Other',
  ]);
});

test('stub exports include re-exported documents and skip undefineds', () => {
  // Shaped like UIKit.tbd: UIKit exports nothing itself and re-exports UIKitCore.
  const exported = tbdExports(`--- !tapi-tbd
tbd-version:     4
install-name:    '/System/Library/Frameworks/Kit.framework/Kit'
reexported-libraries:
  - targets:         [ arm64-ios ]
    libraries:       [ '/System/Library/PrivateFrameworks/KitCore.framework/KitCore' ]
exports:
  - targets:         [ arm64-ios ]
    symbols:         [ _public_function,
                       _second ]
undefineds:
  - targets:         [ arm64-ios ]
    symbols:         [ _imported ]
--- !tapi-tbd
tbd-version:     4
install-name:    '/System/Library/PrivateFrameworks/KitCore.framework/KitCore'
exports:
  - targets:         [ arm64-ios ]
    symbols:         [ _KitApplicationMain ]
    objc-classes:    [ KitView ]
...
`);
  expect([...exported].sort()).toEqual([
    '_KitApplicationMain',
    '_OBJC_CLASS_$_KitView',
    '_OBJC_METACLASS_$_KitView',
    '_public_function',
    '_second',
  ]);
});

const xcrun = spawnSync('xcrun', ['--sdk', 'iphonesimulator', '--show-sdk-path'], {
  encoding: 'utf8',
});

// Builds a simulator dylib from C source and returns the scan's exit status and findings.
function scanPlanted(source) {
  const sdk = xcrun.stdout.trim();
  const directory = mkdtempSync(join(tmpdir(), 'explorerkit-scan-'));
  try {
    const binary = join(directory, 'Planted');
    const sourcePath = join(directory, 'planted.c');
    // abort() keeps an undefined symbol in every planted binary.
    writeFileSync(sourcePath, `#include <stdlib.h>\nvoid stop(void) { abort(); }\n${source}`);
    const build = spawnSync(
      'xcrun',
      [
        '--sdk',
        'iphonesimulator',
        'clang',
        '-dynamiclib',
        '-target',
        'arm64-apple-ios15.1-simulator',
        '-install_name',
        '@rpath/Planted.framework/Planted',
        sourcePath,
        '-o',
        binary,
      ],
      { encoding: 'utf8' }
    );
    expect(build.status, build.stderr).toBe(0);
    const findings = join(directory, 'findings.txt');
    const result = spawnSync('bun', [script, 'planted', binary, sdk, findings], {
      encoding: 'utf8',
    });
    return { status: result.status, findings: readFileSync(findings, 'utf8') };
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

test.skipIf(xcrun.status !== 0)('a planted private selector fails the scan', () => {
  expect(
    scanPlanted('const char *planted(void) { return "_setIconLoadingDelegate:"; }\n')
  ).toEqual({
    status: 1,
    findings: 'planted arm64: private Objective-C name _setIconLoadingDelegate:\n',
  });
});

test.skipIf(xcrun.status !== 0)('a planted UIWebView string fails the scan', () => {
  expect(scanPlanted('const char *planted(void) { return "UIWebView"; }\n')).toEqual({
    status: 1,
    findings: 'planted arm64: forbidden string UIWebView\n',
  });
});

test.skipIf(xcrun.status !== 0)('a planted dlsym call fails the scan', () => {
  expect(
    scanPlanted('#include <dlfcn.h>\nvoid *planted(void) { return dlsym(RTLD_DEFAULT, "f"); }\n')
  ).toEqual({ status: 1, findings: 'planted arm64: calls _dlsym\n' });
});
