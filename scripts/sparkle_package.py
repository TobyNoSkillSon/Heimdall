"""Opt-in Sparkle 2 packaging. Never fetches a framework, contacts a feed or reads a secret."""
import base64
import os
from pathlib import Path
import plistlib
import re
import subprocess
import sys
from urllib.parse import urlsplit
import xml.etree.ElementTree as ET


def require(ok, message):
    if not ok:
        raise ValueError(message)


def https(url):
    u = urlsplit(url)
    require(url.isascii() and all(32 < ord(c) < 127 for c in url) and '\\' not in url
            and u.scheme == 'https' and u.hostname and '.' in u.hostname
            and re.fullmatch(r'[A-Za-z0-9.-]+', u.hostname) and u.port in (None, 443)
            and u.username is None and not u.fragment and not u.query and u.path.startswith('/'),
            'Expected an absolute HTTPS release URL without credentials, query or fragment')
    return url


def settings(feed, key, build):
    raw = base64.b64decode(key, validate=True)
    require(len(raw) == 32 and any(raw) and base64.b64encode(raw).decode() == key, 'Invalid Ed25519 public key')
    require(re.fullmatch(r'[1-9][0-9]{0,17}', build), 'Use a strictly increasing positive build number')
    return dict(SUFeedURL=https(feed), SUPublicEDKey=key, CFBundleVersion=build,
                SUEnableAutomaticChecks=False, SUAutomaticallyUpdate=False)


def signed_team(path):
    subprocess.run(['/usr/bin/codesign', '--verify', '--deep', '--strict', '-R',
                    '=anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13] exists',
                    str(path)], check=True)
    details = subprocess.check_output(['/usr/bin/codesign', '-dv', str(path)], stderr=subprocess.STDOUT)
    team = re.search(rb'^TeamIdentifier=([A-Z0-9]{10})$', details, re.M)
    require(team, 'Missing Developer ID team')
    return team[1]


def embed(app, env):
    framework = Path(env['HEIMDALL_SPARKLE_FRAMEWORK'])
    require(framework.is_absolute() and framework.name == 'Sparkle.framework', 'Expected absolute Sparkle.framework path')
    config = settings(env['HEIMDALL_SPARKLE_FEED'], env['HEIMDALL_SPARKLE_PUBLIC_KEY'], env['HEIMDALL_SPARKLE_BUILD'])
    plist = app/'Contents/Info.plist'
    info = plistlib.loads(plist.read_bytes())
    require(info.get('HeimdallEdition') == 'public' and 'HeimdallTestFixture' not in info, 'Release builds only')
    root = framework.resolve(strict=True)
    for path in framework.rglob('*'):
        if path.is_symlink():
            path.resolve(strict=True).relative_to(root)
    meta = plistlib.loads((framework/'Resources/Info.plist').read_bytes())
    require(meta['CFBundleIdentifier'] == 'org.sparkle-project.Sparkle'
            and meta['CFBundleShortVersionString'].startswith('2.'), 'Expected Sparkle 2')
    signed_team(framework)
    subprocess.run(['/usr/bin/lipo', '-verify_arch', 'arm64', str(framework/'Sparkle')], check=True)
    dest = app/'Contents/Frameworks/Sparkle.framework'
    require(not dest.exists(), 'Unexpected existing Sparkle framework')
    dest.parent.mkdir(exist_ok=True)
    subprocess.run(['/usr/bin/ditto', str(framework), str(dest)], check=True)
    info.update(config)
    plist.write_bytes(plistlib.dumps(info))


def appcast(info, url, size, signature):
    settings(info['SUFeedURL'], info['SUPublicEDKey'], info['CFBundleVersion'])
    require(len(base64.b64decode(signature, validate=True)) == 64 and size > 0, 'Invalid archive signature or size')
    root = ET.Element('rss', {'version': '2.0', 'xmlns:sparkle': 'http://www.andymatuschak.org/xml-namespaces/sparkle'})
    channel = ET.SubElement(root, 'channel')
    ET.SubElement(channel, 'title').text = info['CFBundleName']
    item = ET.SubElement(channel, 'item')
    ET.SubElement(item, 'sparkle:version').text = info['CFBundleVersion']
    ET.SubElement(item, 'sparkle:shortVersionString').text = info['CFBundleShortVersionString']
    ET.SubElement(item, 'sparkle:minimumSystemVersion').text = info['LSMinimumSystemVersion']
    ET.SubElement(item, 'enclosure', {'url': https(url), 'length': str(size),
                                     'type': 'application/octet-stream', 'sparkle:edSignature': signature})
    return ET.tostring(root, encoding='utf-8', xml_declaration=True)


def verify(app):
    require(signed_team(app) == signed_team(app/'Contents/Frameworks/Sparkle.framework'),
            'The app and embedded Sparkle must use the same Developer ID team')


if __name__ == '__main__':
    mode, bundle, *args = sys.argv[1:]
    app = Path(bundle)
    if mode == 'embed':
        embed(app, os.environ)
    elif mode == 'verify':
        verify(app)
    elif mode == 'feed':
        verify(app)
        archive = Path(args[0])
        info = plistlib.loads((app/'Contents/Info.plist').read_bytes())
        url = os.environ['HEIMDALL_SPARKLE_ARCHIVE_URL']
        require(urlsplit(url).path.endswith('/' + archive.name), 'Archive URL must name this ZIP')
        signature = Path(str(archive) + '.sig').read_text().split()[2]
        (archive.parent/'appcast.xml').write_bytes(appcast(info, url, archive.stat().st_size, signature))
    else:
        sys.exit('Unknown packaging mode')
