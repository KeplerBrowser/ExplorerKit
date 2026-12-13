import { spawnSync } from 'node:child_process';
import {
  existsSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

import { expect, test } from 'bun:test';

const darwinTest = process.platform === 'darwin' ? test : test.skip;

function expectIOSPodProjectionUsesExplorerKitFFI(podspec: string) {
  expect(
    podspec
      .match(/^\s*s\.(?:source_files|swift_version|frameworks|vendored_frameworks)\s*=.*$/gm)
      ?.map((line) => line.trim())
  ).toEqual([
    's.source_files = "ios/ExplorerView.mm", "ios/ExplorerWebView.swift"',
    's.swift_version = "5.9"',
    's.frameworks   = "UIKit"',
    's.vendored_frameworks = "ios/ExplorerKitFFI.xcframework"',
  ]);
  expect(podspec).toContain(
    's.platforms    = { :ios => min_ios_version_supported }'
  );
  expect(
    [
      ...podspec.matchAll(
        /^\s*s\.dependency\s*(?:\(\s*)?["']([^"']+)["']/gm
      ),
    ].map(([, dependency]) => dependency)
  ).toEqual([
    'React-Core',
    'React-Codegen',
    'RCT-Folly',
    'RCTRequired',
    'RCTTypeSafety',
    'ReactCommon/turbomodule/core',
  ]);
  expect(podspec).not.toMatch(/:\s*(?:osx|macos)\b/);
  expect(podspec).not.toMatch(/(?:macOS|EXPLORERKIT_BUILD_FROM_SOURCE|ExplorerKitMacOSBinary)/);
  expect(podspec).not.toMatch(/\b(?:vendored_libraries|prepare_command|script_phase)\b/);
  expect(podspec).not.toMatch(/\b(?:cargo|curl|download|postinstall)\b/i);
  expect(podspec).not.toMatch(/\bsystem\s*\(/);
}

test('iOS Fabric commands reach ExplorerKitFFI unchanged', () => {
  const shell = readFileSync(
    new URL('../../ios/ExplorerView.mm', import.meta.url),
    'utf8'
  );
  const view = readFileSync(
    new URL('../../ios/ExplorerWebView.swift', import.meta.url),
    'utf8'
  );

  // The Fabric shell only routes: WebKit lives behind ExplorerKitFFI.
  expect(shell).toContain('static_assert(EXPLORERKIT_FFI_CONTRACT == 3');
  expect(shell).toContain(`- (void)handleCommand:(const NSString *)commandName args:(const NSArray *)args
{
  RCTExplorerViewHandleCommand(self, commandName, args);
}`);
  expect(shell).toContain(`- (void)sendControllerCommand:(NSString *)commandJson
{
  [_webView sendControllerCommand:commandJson];
}`);
  expect(shell).not.toMatch(/\bWK[A-Z]\w+/);
  expect(view).not.toContain('import WebKit');
  expect(view).toContain('@objc(EKExplorerWebView)');
  expect(view).not.toMatch(/^(?:public|open) /m);

  // One runtime on WebKit's default store; commands pass through as bytes.
  expect(view).toContain('static let shared = ExplorerKitRuntime()');
  expect(view).toMatch(/retained\.toOpaque\(\),\s*nil,\s*&created/);
  expect(view).toContain(
    'explorerkit_ffi_view_dispatch_command(view, $0.baseAddress, $0.count)'
  );

  // No timers: an unanswered request waits; with no handler, WebKit's default at once.
  expect(view).not.toMatch(/\b(?:Timer|asyncAfter|DispatchTime|perform\(.*afterDelay)/);
  expect(view).toContain(
    'answer(["command": "resolveNavigationRequest", "navigationId": navigationId, "allow": true])'
  );
  expect(view).toContain('"confirmed": payload["kind"] as? String == "alert", "promptValue": NSNull(),');
  // A refused evaluation still settles its promise.
  expect(view).toContain('["evaluationId": evaluationId, "ok": false, "errorType": "InternalError"]');
});

test('iOS CocoaPods projection selects ExplorerKitFFI', () => {
  const podspec = readFileSync(
    new URL('../../ExplorerKit.podspec', import.meta.url),
    'utf8'
  );
  const packageJson = JSON.parse(
    readFileSync(new URL('../../package.json', import.meta.url), 'utf8')
  ) as { scripts: Record<string, string> };

  expectIOSPodProjectionUsesExplorerKitFFI(podspec);
  expect(podspec).toContain('s.dependency "React-Core"');
  expect(packageJson.scripts).not.toHaveProperty('preinstall');
  expect(packageJson.scripts).not.toHaveProperty('install');
  expect(packageJson.scripts).not.toHaveProperty('postinstall');
  expect(Object.values(packageJson.scripts).join('\n')).not.toContain(
    'prepare-macos-source'
  );
});

darwinTest('an isolated iOS CocoaPods resolution does not require the macOS binary pod', () => {
  const packageRoot = dirname(
    dirname(dirname(fileURLToPath(import.meta.url)))
  );
  const packageJson = JSON.parse(
    readFileSync(new URL('../../package.json', import.meta.url), 'utf8')
  ) as { version: string };
  const temporaryRoot = mkdtempSync(
    join(tmpdir(), 'explorerkit-ios-pod-resolution-')
  );
  const specRepository = join(temporaryRoot, 'specs.git');
  const podfile = `source ${JSON.stringify(pathToFileURL(specRepository).href)}

install! 'cocoapods', :integrate_targets => false
platform :ios, '15.1'

class << ::Pod
  def min_ios_version_supported
    '15.1'
  end

  def install_modules_dependencies(_spec)
  end
end

target 'ExplorerKitIOSProjection' do
  pod 'ExplorerKit', :path => ${JSON.stringify(packageRoot)}
end
`;

  try {
    expect(
      spawnSync('git', ['init', '--bare', specRepository], {
        stdio: 'ignore',
      }).status
    ).toBe(0);
    writeFileSync(join(temporaryRoot, 'Podfile'), podfile);
    const result = spawnSync('pod', ['install', '--no-repo-update'], {
      cwd: temporaryRoot,
      env: {
        ...process.env,
        COCOAPODS_DISABLE_STATS: 'true',
        CP_HOME_DIR: join(temporaryRoot, 'cocoapods-home'),
      },
      stdio: 'inherit',
    });

    expect(result.status).toBe(0);
    expect(existsSync(join(temporaryRoot, 'Podfile.lock'))).toBe(true);
    const lockfile = readFileSync(join(temporaryRoot, 'Podfile.lock'), 'utf8');
    expect(lockfile).toContain(`- ExplorerKit (${packageJson.version})`);
    expect(lockfile).not.toContain('ExplorerKitMacOS');
    expect(lockfile).not.toContain('ExplorerKitMacOSBinary');
  } finally {
    rmSync(temporaryRoot, { force: true, recursive: true });
  }
});
