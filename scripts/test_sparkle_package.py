"""Offline fixtures only. No signing identity, update check or power activity."""
import base64
import unittest
import xml.etree.ElementTree as ET
import sparkle_package as sp


class Packaging(unittest.TestCase):
    feed = 'https://updates.example.org/appcast.xml'
    key = base64.b64encode(bytes(range(32))).decode()

    def test_bad_inputs(self):
        for url in ['http://example.org/a', 'https://user@example.org/a', 'https:///a',
                    'https://example.org/a?token=x', 'file:///a', 'https://example.org/a\nb']:
            with self.assertRaises(ValueError):
                sp.settings(url, self.key, '2')
        for key in ['', 'garbage', base64.b64encode(bytes(32)).decode()]:
            with self.assertRaises(ValueError):
                sp.settings(self.feed, key, '2')
        for build in ['0', '1.2', '-1', '']:
            with self.assertRaises(ValueError):
                sp.settings(self.feed, self.key, build)

    def test_archive(self):
        info = sp.settings(self.feed, self.key, '23')
        self.assertFalse(info['SUEnableAutomaticChecks'])
        self.assertFalse(info['SUAutomaticallyUpdate'])
        info.update(CFBundleName='Fixture & Co', CFBundleShortVersionString='1.0', LSMinimumSystemVersion='14.4')
        sig = base64.b64encode(bytes(range(64))).decode()
        url = 'https://updates.example.org/fixture.zip'
        xml = ET.fromstring(sp.appcast(info, url, 123, sig))
        ns = '{http://www.andymatuschak.org/xml-namespaces/sparkle}'
        self.assertEqual(xml.findtext('channel/item/' + ns + 'version'), '23')
        item = xml.find('channel/item/enclosure')
        self.assertEqual(item.get(ns + 'edSignature'), sig)
        self.assertEqual(item.get('length'), '123')
        self.assertEqual(item.get('url'), url)
        for size, bad in [(0, sig), (1, 'bad')]:
            with self.assertRaises(ValueError):
                sp.appcast(info, url, size, bad)


if __name__ == '__main__':
    unittest.main()
