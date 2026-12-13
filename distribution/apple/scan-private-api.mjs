// Checks one iOS framework binary for private Apple API, for App Store review.
// usage: scan-private-api.mjs <library identifier> <binary> <SDK path> <findings file>
//
// It fails on:
// - an Objective-C selector or class name that starts with "_", as a string or as a
//   linked class. objc2 registers selectors at run time from C strings, so the scan
//   reads __cstring as well as the Objective-C name sections.
// - a string naming UIWebView, which App Store review rejects, or a private framework path.
// - a dynamic dependency outside /System/Library/Frameworks and /usr/lib.
// - an undefined symbol that the public SDK library it binds to does not export.
// - a call to dlopen or dlsym, which could reach any of the above at run time.
// It does not know every name Apple treats as private, only these shapes. It is not
// App Store validation.
import { spawnSync } from 'node:child_process';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { basename, join } from 'node:path';

// Selectors such as "_setIconLoadingDelegate:" and "_pageForTesting", and classes
// such as "_WKAutomationSession". C++ names such as "_ZN3foo" do not match.
const privateName =
  /^_(?:[a-z][A-Za-z0-9]*(?::(?:[A-Za-z][A-Za-z0-9]*:)*)?|[A-Z]{2,}[A-Z][a-z][A-Za-z0-9]*)$/;
// A linked private class, such as _OBJC_CLASS_$__WKAutomationSession. Public stubs
// export some private classes, so being exported does not make a class public.
const privateClass = /^_OBJC_(?:META)?CLASS_\$__/;

export function privateNames(strings) {
  return [...new Set(strings.filter((string) => privateName.test(string)))].sort();
}

export function forbiddenStrings(strings) {
  return [
    ...new Set(strings.filter((string) => /UIWebView|\/PrivateFrameworks\//.test(string))),
  ].sort();
}

const runtimeLoaders = new Set(['_dlopen', '_dlsym']);

export function privateDependencies(dependencies) {
  return dependencies.filter(
    (dependency) =>
      !dependency.startsWith('/System/Library/Frameworks/') &&
      !dependency.startsWith('/usr/lib/')
  );
}

const exportKeys = {
  symbols: '',
  'weak-symbols': '',
  'thread-local-symbols': '',
  'objc-classes': ['_OBJC_CLASS_$_', '_OBJC_METACLASS_$_'],
  'objc-eh-types': ['_OBJC_EHTYPE_$_'],
  'objc-ivars': ['_OBJC_IVAR_$_'],
};

// The symbols a public library's text-based stub (tbd v4) exports, its re-exported
// documents included: UIKit's public API sits in UIKitCore, which UIKit re-exports.
// Target lists are ignored, so an arm64e-only export counts for arm64 too.
export function tbdExports(text) {
  const exported = new Set();
  for (const document of text.split(/^--- !tapi-tbd/m).slice(1)) {
    // Top-level sections start at column zero; only exports and reexports count.
    for (const section of document.split(/^(?=[a-z-]+:)/m)) {
      if (!/^(?:exports|reexports):/.test(section)) {
        continue;
      }
      for (const [, key, list] of section.matchAll(/([a-z-]+):\s*\[([^\]]*)\]/g)) {
        const prefixes = exportKeys[key];
        if (prefixes === undefined) {
          continue;
        }
        for (const raw of list.split(',')) {
          const name = raw.trim().replace(/^'|'$/g, '');
          if (!name) {
            continue;
          }
          if (prefixes === '') {
            exported.add(name);
          } else {
            for (const prefix of prefixes) {
              exported.add(`${prefix}${name}`);
            }
          }
        }
      }
    }
  }
  return exported;
}

function run(command, args) {
  const result = spawnSync(command, args, { encoding: 'utf8', maxBuffer: 1 << 30 });
  if (result.status !== 0) {
    throw new Error(`${command} ${args.join(' ')} failed: ${result.stderr}`);
  }
  return result.stdout;
}

function sectionStrings(binary, architecture, segment, section) {
  return run('xcrun', ['otool', '-arch', architecture, '-X', '-v', '-s', segment, section, binary])
    .split('\n')
    .filter(Boolean);
}

// The SDK stub for an installed library path.
function stubFor(sdk, dependency) {
  const library = join(sdk, dependency);
  return library.endsWith('.dylib') ? library.replace(/\.dylib$/, '.tbd') : `${library}.tbd`;
}

// nm names a library by its file name up to the first dot: libSystem, libobjc, WebKit.
const shortName = (dependency) => basename(dependency).split('.')[0];

function scan(identifier, binary, sdk) {
  const findings = [];
  const architectures = run('xcrun', ['lipo', '-archs', binary]).trim().split(/\s+/);
  for (const architecture of architectures) {
    const strings = [
      ...sectionStrings(binary, architecture, '__TEXT', '__cstring'),
      ...sectionStrings(binary, architecture, '__TEXT', '__objc_methname'),
      ...sectionStrings(binary, architecture, '__TEXT', '__objc_classname'),
    ];
    for (const name of privateNames(strings)) {
      findings.push(`${identifier} ${architecture}: private Objective-C name ${name}`);
    }
    for (const string of forbiddenStrings(strings)) {
      findings.push(`${identifier} ${architecture}: forbidden string ${string}`);
    }

    const dependencies = run('xcrun', ['otool', '-arch', architecture, '-L', binary])
      .split('\n')
      .slice(1)
      .map((line) => line.trim().split(' ')[0])
      .filter(Boolean);
    // The first entry is the framework's own install name.
    const linked = dependencies.slice(1);
    for (const dependency of privateDependencies(linked)) {
      findings.push(`${identifier} ${architecture}: links ${dependency}`);
    }

    const exportsByLibrary = new Map();
    for (const dependency of linked) {
      const stub = stubFor(sdk, dependency);
      if (!existsSync(stub)) {
        findings.push(`${identifier} ${architecture}: no SDK stub for ${dependency}`);
        continue;
      }
      exportsByLibrary.set(shortName(dependency), tbdExports(readFileSync(stub, 'utf8')));
    }
    let undefinedSymbols = 0;
    for (const line of run('xcrun', ['nm', '-arch', architecture, '-m', '-u', binary]).split('\n')) {
      const match = /^\s*\(undefined\)(?: weak)? external (\S+) \(from ([^)]+)\)/.exec(line);
      if (!match) {
        continue;
      }
      undefinedSymbols += 1;
      const [, symbol, library] = match;
      if (runtimeLoaders.has(symbol)) {
        findings.push(`${identifier} ${architecture}: calls ${symbol}`);
      } else if (privateClass.test(symbol)) {
        findings.push(`${identifier} ${architecture}: private Objective-C class ${symbol}`);
      } else if (!exportsByLibrary.get(library)?.has(symbol)) {
        findings.push(`${identifier} ${architecture}: ${symbol} is not public in ${library}`);
      }
    }
    // A framework that links the system always imports something; none read means
    // nm's output changed and the check saw nothing.
    if (undefinedSymbols === 0) {
      findings.push(`${identifier} ${architecture}: read no undefined symbols from nm`);
    }
  }
  return findings;
}

if (import.meta.main) {
  const [identifier, binary, sdk, findingsPath] = process.argv.slice(2);
  if (!findingsPath) {
    throw new Error(
      'usage: scan-private-api.mjs <library identifier> <binary> <SDK path> <findings file>'
    );
  }
  const findings = scan(identifier, binary, sdk);
  writeFileSync(
    findingsPath,
    findings.length === 0 ? `${identifier}: no private API found\n` : `${findings.join('\n')}\n`
  );
  if (findings.length > 0) {
    console.error(findings.join('\n'));
    process.exit(1);
  }
  console.log(`${identifier}: no private API found`);
}
