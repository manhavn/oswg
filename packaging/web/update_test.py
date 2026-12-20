"""Isolated tests for version inventory and removal policy; no network or system calls."""
import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.dont_write_bytecode = True
SPEC = importlib.util.spec_from_file_location('update', Path(__file__).with_name('update.py'))
update = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(update)


class VersionPolicy(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.installs = self.root / 'installs'
        self.installs.mkdir()
        self.config = self.root / 'config.toml'
        self.config.write_text('[tools]\n"github:manhavn/oswg" = "0.1.2"\n')
        for name in ('0.1.0', '0.1.1', '0.1.2'):
            path = self.installs / name
            path.mkdir()
            (path / 'oswg').write_bytes(b'x' * (4 + int(name[-1])))
        (self.installs / 'latest').symlink_to('./0.1.2')
        self.patches = [
            patch.object(update, 'INSTALLS', self.installs),
            patch.object(update, 'CONFIG', self.config),
        ]
        for p in self.patches:
            p.start()

    def tearDown(self):
        for p in self.patches:
            p.stop()
        self.temp.cleanup()

    def test_inventory_marks_current_pin_alias_and_sizes(self):
        data = update.installed_versions('0.1.2')
        self.assertEqual([v['version'] for v in data['versions']], ['0.1.2', '0.1.1', '0.1.0'])
        self.assertEqual([v['removable'] for v in data['versions']], [False, True, True])
        self.assertTrue(data['versions'][0]['current'] and data['versions'][0]['pinned'])
        self.assertEqual(data['versions'][1]['size_bytes'], 5)
        self.assertTrue(data['versions'][0]['aliased'])
        self.assertFalse(data['versions'][1]['aliased'])

    def test_non_version_directories_and_dangling_aliases_are_safe(self):
        (self.installs / 'latest').unlink()
        (self.installs / 'latest').symlink_to('./0.1.1')
        (self.installs / '0.1.9').symlink_to('./missing')
        self.assertEqual(update.alias_targets('0.1.2', '0.1.2'), {'0.1.1'})
        self.assertEqual([v['version'] for v in update.installed_versions('0.1.2')['versions']], ['0.1.2', '0.1.1', '0.1.0'])

    def test_generated_selectors_do_not_hide_old_versions(self):
        (self.installs / '0.1.0').rename(self.installs / '0.0.9')
        (self.installs / '0.0').symlink_to('./0.0.9')
        (self.installs / 'global').symlink_to('./0.1.1')
        rows = update.installed_versions('0.1.2')['versions']
        self.assertEqual([v['version'] for v in rows if v['removable']], ['0.1.1', '0.0.9'])

        (self.installs / 'rollback').symlink_to('./0.0')
        rows = update.installed_versions('0.1.2')['versions']
        self.assertEqual([v['version'] for v in rows if v['removable']], ['0.1.1'])
        with self.assertRaisesRegex(update.RequestError, 'tham chiếu'):
            update.remove_version({'action': 'remove', 'version': '0.0.9'}, '0.1.2')

    def test_global_remains_protected_without_a_matching_active_pin(self):
        (self.installs / 'global').symlink_to('./0.1.1')
        self.assertFalse(update.installed_versions('0.1.0')['versions'][1]['removable'])
        self.config.unlink()
        with self.assertRaisesRegex(update.RequestError, 'tham chiếu'):
            update.remove_version({'action': 'remove', 'version': '0.1.1'}, '0.1.2')

    def test_removal_fails_when_directory_remains(self):
        with patch.object(update, 'run', return_value=''):
            with self.assertRaises(RuntimeError):
                update.remove_version({'action': 'remove', 'version': '0.1.1'}, '0.1.2')
        self.assertTrue((self.installs / '0.1.1').is_dir())

    def test_removal_protects_current_pin_aliases_and_malformed_requests(self):
        (self.installs / 'latest').unlink()
        (self.installs / 'latest').symlink_to('./0.1.1')
        for bad in ('0.1.1', '0.1.2', '0.1.9', '9.9.9', '../oswg', ''):
            with self.assertRaises(update.RequestError):
                update.remove_version({'action': 'remove', 'version': bad}, '0.1.2')
        for bad in (
            None, {'action': 'remove'}, {'action': 'remove', 'version': '0.1.0', 'x': 1},
            {'action': 'exec', 'version': '0.1.0'}, {'action': 'versions', 'version': '0.1.0'},
        ):
            with self.assertRaises(update.RequestError):
                update.remove_version(bad, '0.1.2')
        self.assertTrue((self.installs / '0.1.0').is_dir())
        with patch.object(update, 'run', side_effect=RuntimeError('unexpected')):
            for bad in ('0.1.1', '0.1.2', '0.1.9', '9.9.9', '../oswg', ''):
                with self.assertRaises(update.RequestError):
                    update.remove_version({'action': 'remove', 'version': bad}, '0.1.2')


    def test_removal_delegates_to_mise_and_reports_inventory(self):
        (self.installs / 'global').symlink_to('./0.1.1')
        calls = []
        def fake_run(*args, **kwargs):
            calls.append(args)
            (self.installs / '0.1.1' / 'oswg').unlink()
            (self.installs / '0.1.1').rmdir()
            return ''
        with patch.object(update, 'run', fake_run):
            result = update.remove_version({'action': 'remove', 'version': '0.1.1'}, '0.1.2')
        self.assertEqual(calls, [
            ('/usr/local/bin/mise', 'uninstall', '--yes', 'github:manhavn/oswg@0.1.1'),
        ])
        self.assertEqual(result['removed'], '0.1.1')
        self.assertIn('v0.1.1', result['message'])
        self.assertFalse((self.installs / '0.1.1').exists())
        self.assertTrue((self.installs / '0.1.2').is_dir())

    def test_missing_pin_is_allowed_only_for_non_version_installations(self):
        self.config.write_text('[tools]\nunrelated = "1.0.0"\n')
        self.assertEqual(update.pinned_version(), None)
        self.config.write_text('[tools]\n"github:manhavn/oswg" = "latest"\n')
        with self.assertRaises(RuntimeError):
            update.pinned_version()

    def test_health_url_follows_configured_service_bind(self):
        with patch.object(update, 'SERVICE_UNIT', self.root / 'oswg.service'):
            unit = self.root / 'oswg.service'
            unit.write_text('[Service]\nExecStart=/usr/local/share/mise/shims/oswg serve --host 0.0.0.0 --port 28473\n')
            self.assertEqual(update.health_url(), 'http://127.0.0.1:28473/api/v1/health')
            unit.write_text('ExecStart=oswg serve --host=::1 --port=8080\n')
            self.assertEqual(update.health_url(), 'http://[::1]:8080/api/v1/health')
            unit.write_text('ExecStart=oswg serve --host 192.168.110.4 --port 28473\n')
            self.assertEqual(update.health_url(), 'http://192.168.110.4:28473/api/v1/health')
        with patch.object(update, 'SERVICE_UNIT', self.root / 'missing.service'):
            self.assertEqual(update.health_url(), 'http://127.0.0.1:8080/api/v1/health')


if __name__ == '__main__':
    unittest.main()
