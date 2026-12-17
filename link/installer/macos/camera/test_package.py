"""Validate the opt-in boundary and bundle layout. Never request an identity."""
import datetime
import unittest
from unittest.mock import patch
import package_camera as camera


class PackageTests(unittest.TestCase):
    def test_preview_never_installs_or_requires_provisioning(self):
        self.assertIsNone(camera.request({}, False))
        for value in ("", "-"):
            with self.assertRaises(ValueError):
                camera.request(dict(EVANI_MAC_CAMERA="1", EVANI_MAC_SIGN_IDENTITY=value), False)
        with self.assertRaises(ValueError):
            camera.request(dict(EVANI_MAC_CAMERA="1", EVANI_MAC_SIGN_IDENTITY="example"), True)

        with self.assertRaisesRegex(ValueError, "Installer identity"):
            camera.request(dict(EVANI_MAC_CAMERA="1", EVANI_MAC_SIGN_IDENTITY="example"), False)

    def test_mach_service_and_entitlements(self):
        team = "ABCD123456"
        info = camera.info(team, "0.7.8")
        self.assertEqual(info["CFBundlePackageType"], "SYSX")
        self.assertEqual(info["CFBundleIdentifier"] + ".systemextension", camera.EXTENSION)
        app = camera.entitlements(team,False,True)
        ext = camera.entitlements(team,True,False)
        self.assertTrue(app[camera.INSTALL])
        self.assertEqual(app[camera.GROUPS], ext[camera.GROUPS])
        self.assertTrue(info["CMIOExtension"]["CMIOExtensionMachServiceName"].startswith(ext[camera.GROUPS][0]+"."))
        self.assertTrue(ext[camera.SANDBOX])
        self.assertEqual(set(ext), {camera.SANDBOX, camera.GROUPS})

    def test_invalid_profiles_are_rejected_before_signing(self):
        team = "ABCD123456"
        ent = {camera.TEAM:team, camera.APP_ID: team+"."+camera.HOST, camera.INSTALL:True}
        future = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(hours=1)
        p = dict(Entitlements=ent, TeamIdentifier=[team], ExpirationDate=future, DeveloperCertificates=[b"fixture"])
        self.assertEqual(camera.team_for(p,camera.HOST,True),team)
        with self.assertRaises(ValueError):
            camera.team_for(p,camera.CAMERA)
        for key, value in [(camera.INSTALL,False),("get-task-allow",True),(camera.TEAM,"OTHER12345")]:
            with self.assertRaises(ValueError):
                camera.team_for(dict(p,Entitlements={**ent,key:value}),camera.HOST,True)
        with self.assertRaises(ValueError):
            camera.team_for(dict(p,ExpirationDate=future-datetime.timedelta(days=1)),camera.HOST,True)
        env = dict(EVANI_MAC_CAMERA="1",EVANI_MAC_SIGN_IDENTITY="example",EVANI_MAC_INSTALLER_IDENTITY="installer",EVANI_MAC_APP_PROFILE="app",EVANI_MAC_CAMERA_PROFILE="ext")
        other = "OTHER12345"
        ext = dict(p,TeamIdentifier=[other],Entitlements={camera.TEAM:other,camera.APP_ID:other+"."+camera.CAMERA})
        with patch.object(camera,"profile_from",side_effect=[p,ext]), self.assertRaises(ValueError):
            camera.request(env,False)


if __name__ == "__main__":
    unittest.main()
