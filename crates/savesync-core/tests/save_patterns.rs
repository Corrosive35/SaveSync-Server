use savesync_core::{LogicalPath, SavePattern, is_sensitive_path};

#[derive(Debug, PartialEq)]
enum Verdict {
    Refused,
    Sensitive,
    Accepted,
}

fn verdict(text: &str) -> Verdict {
    match SavePattern::parse(text) {
        Err(_) => Verdict::Refused,
        Ok(pattern) if pattern.is_sensitive() => Verdict::Sensitive,
        Ok(_) => Verdict::Accepted,
    }
}

#[test]
fn bypasses_and_missing_entries() {
    use Verdict::*;
    let cases = [
        ("<winAppData>/Microsoft./Credentials/x", Sensitive),
        ("<winAppData>/Microsoft /Credentials/x", Sensitive),
        ("<winAppData>/MICROS~1/Credentials/x", Refused),
        ("<winAppData>/Micro\u{17f}oft/Credentials/x", Sensitive),
        ("<winAppData>/Mozilla./Firefox/Profiles/p/key4.db", Sensitive),
        ("<winAppData>/\u{ff2d}icrosoft/Credentials/x", Sensitive),
        ("<winLocalAppData>/Microsoft/Credentials/x", Sensitive),
        ("<winLocalAppData>/Microsoft/Vault/x", Sensitive),
        ("<home>/AppData/Local/Microsoft/Credentials/x", Sensitive),
        ("<home>/.config/google-chrome/Default/Cookies", Sensitive),
        ("<xdgConfig>/google-chrome/Default/Login Data", Sensitive),
        ("<xdgConfig>/microsoft-edge/Default/Cookies", Sensitive),
        ("<winLocalAppData>/Vivaldi/User Data/Default/Cookies", Sensitive),
        ("<winAppData>/Opera Software/Opera Stable/Cookies", Sensitive),
        ("<winAppData>/Thunderbird/Profiles/p/logins.json", Sensitive),
        ("<winAppData>/discord/Local Storage/leveldb/000003.log", Sensitive),
        ("<xdgData>/kwalletd/kdewallet.kwl", Sensitive),
        ("<home>/.config/systemd/user/jeu.service", Sensitive),
        ("<xdgConfig>/systemd/user/default.target.wants/jeu.service", Sensitive),
        ("<xdgConfig>/environment.d/jeu.conf", Sensitive),
        ("<xdgConfig>/gh/hosts.yml", Sensitive),
        ("<xdgConfig>/rclone/rclone.conf", Sensitive),
        ("<root>/config/config.vdf", Sensitive),
        ("<root>/config/loginusers.vdf", Sensitive),
        ("<root>/userdata/*/config/localconfig.vdf", Sensitive),
        ("<winLocalAppData>/SaveSync/state.sqlite", Sensitive),
        ("<home>/AppData/Local/SaveSync/state.sqlite", Sensitive),
        ("<winAppData>/SaveSync/x", Sensitive),
        ("<base>/game/script.rpy", Sensitive),
        ("<base>/Jeu.x86_64", Sensitive),
        ("<base>/start.py", Sensitive),
        ("<winDocuments>/WindowsPowerShell/profile.psm1", Sensitive),
        ("<winAppData>/Jeu/x.hta", Sensitive),
        ("<winAppData>/Jeu/x.reg", Sensitive),
        ("<winAppData>/Jeu/x.url", Sensitive),
        ("<home>/Documents/**", Refused),
        ("<home>/Desktop/**", Refused),
        ("<winDocuments>/My Games/**", Refused),
        ("<base>/**", Refused),
        ("<root>/userdata/**", Refused),
        ("<home>/**/*.sav", Refused),
        ("<winPublic>/Documents/**", Refused),
        ("<home>/?ssh/id_ed25519", Sensitive),
        ("<home>/[.]ssh/x", Refused),
        ("<winAppData>/Micro*/Credentials/x", Sensitive),
        ("<winLocalAppData>/Google/Chr?me/User Data/x", Sensitive),
        ("<xdgConfig>/savesyn?/config.toml", Sensitive),
        ("<xdgConfig>/*/config.toml", Sensitive),
        ("<Home>/Jeu/x", Refused),
        ("<HOME>/.ssh/x", Refused),
        ("<futureroot>/x", Accepted),
        ("<futureroot>/.ssh/id_rsa", Sensitive),
        ("<home>/.config/savesync/config.toml", Sensitive),
        ("<home>/.config/SAVESYNC/config.toml", Sensitive),
        ("<home>/.config/savesync./x", Sensitive),
        ("<home>/.local/share/savesync./x", Sensitive),
        ("<home>/.local/share/savesync /x", Sensitive),
        ("<xdgData>/savesync./x", Sensitive),
        ("<winDir>/System32/drivers/etc/hosts", Sensitive),
        (
            "<winProgramData>/Microsoft/Windows/Start Menu/Programs/StartUp/x.cmd",
            Sensitive,
        ),
        ("<winAppData>/Jeu/x.KDBX.", Sensitive),
        ("<winAppData>/Jeu/x.exe:stream", Refused),
        ("<winAppData>/Jeu/x.exe::$DATA", Refused),
        ("<winAppData>/Geoplanetical/saves/*.gsav", Accepted),
    ];
    let wrong: Vec<String> = cases
        .iter()
        .filter(|(text, expected)| verdict(text) != *expected)
        .map(|(text, expected)| format!("{text} : {:?} au lieu de {expected:?}", verdict(text)))
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");

    let nfd = SavePattern::parse("<home>/Jeu\u{301}/x").unwrap();
    let nfc = SavePattern::parse("<home>/Je\u{fa}/x").unwrap();
    assert_eq!(nfd, nfc, "NFD et NFC donnent le même motif");

    for file in [
        "<home>/.ssh/id_ed25519",
        "<xdgConfig>/savesync/config.toml",
        "<winLocalAppData>/SaveSync/state.sqlite",
        "<winLocalAppData>/Google/Chrome/User Data/x",
        "<winAppData>/Microsoft./Credentials/x",
        "<winAppData>/Micro\u{17f}oft/Credentials/x",
        "<winAppData>/Jeu/x.EXE. ",
    ] {
        assert!(is_sensitive_path(&LogicalPath::parse(file).unwrap()), "{file}");
    }
}

fn check(cases: &[&str], expected: &[Verdict]) -> Vec<String> {
    cases
        .iter()
        .map(|text| (text, verdict(text)))
        .filter(|(_, got)| !expected.contains(got))
        .map(|(text, got)| format!("{text} : {got:?}, attendu {expected:?}"))
        .collect()
}

#[test]
fn second_review() {
    use Verdict::*;
    let mut wrong = check(
        &[
            "<winAppData>/Microsoft./Credentials/x",
            "<winAppData>/Microsoft /Credentials/x",
            "<winAppData>/MICROS~1/Credentials/x",
            "<winAppData>/Micro\u{17f}oft/Credentials/x",
            "<winAppData>/Jeu/x.exe::$DATA",
            "<winAppData>/Jeu/x.exe:flux",
            "<winLocalAppData>/SaveSync/state.sqlite",
            "<home>/AppData/Local/SaveSync/state.sqlite",
            "<winAppData>/SaveSync/x",
            "<winLocalAppData>/Microsoft/Credentials/x",
            "<home>/.config/google-chrome/Default/Cookies",
            "<xdgConfig>/systemd/user/jeu.service",
            "<root>/userdata/*/config/localconfig.vdf",
            "<root>/config/config.vdf",
            "<base>/game/script.rpy",
            "<home>/Documents/**",
            "<base>/**",
            "<root>/userdata/**",
            "<home>/?ssh/id_ed25519",
            "<winAppData>/Micro*/Credentials/x",
            "<xdgConfig>/savesyn?/config.toml",
            "<xdgConfig>/*/config.toml",
            "<home>/[.]ssh/x",
            "<winDir>/System32/drivers/etc/hosts",
            "<winPublic>/Documents/**",
            "<home>/Saved Games/**",
            "<winLocalAppData>/Google/*/User Data/Default/Login Data",
            "<winLocalAppData>/Google/*/User Data/**",
            "<home>/AppData/Local/Google/*/User Data/**",
            "<home>/AppData/*/Google/*/User Data/x",
            "<winLocalAppData>/Microsoft/*/x",
            "<home>/Jeu/../.ssh/x",
            "<home>/Jeu/*/../.ssh",
            "<xdgConfig>/Jeu/**/savesync/x",
            "<home>/x/../Documents/**",
            "<winLocalAppData>/Steam/**",
            "<home>/.local/share/Steam/**",
            "<home>/.local/share/Steam/config/**",
            "<home>/.local/share/Steam/userdata/1/config/localconfig.vdf",
            "<winLocalAppData>/Mozilla/x",
            "<xdgData>/SAVESYNC/x",
            "<xdgData>/save\u{17f}ync/x",
            "<home>/.\u{ff53}sh/x",
            "<xdgData>/\u{ff53}avesync/x",
            "<home>/Documents/**/Jeu/x",
            "<winDocuments>/*/Jeu/**",
            "<home>/.factorio/saves/*",
            "<home>/.minecraft/saves/**",
            "<home>/.var/app/com.example.Jeu/data/Jeu/*",
            "<base>/*",
            "<winAppData>/Jeu/*.*",
            "<winAppData>/Jeu/*.ex?",
            "<winAppData>/Jeu/*.key",
            "<winAppData>/Jeu/{GUID}/x",
            "<winAppData>/Jeu/Discord/x",
            "<winAppData>/Jeu/config.vdf",
            "<winAppData>/Jeu/save.so.1",
            "<winAppData>/Jeu/data.so",
            "<winAppData>/Jeu/game.run",
            "<winAppData>/Jeu/x.command",
        ],
        &[Refused, Sensitive],
    );
    wrong.extend(check(
        &[
            "<winDocuments>/My Games/Skyrim Special Edition/Saves/*",
            "<winDocuments>/My Games/Fallout4/Saves/*.fos",
            "<winDocuments>/My Games/Terraria/Players/*.plr",
            "<winDocuments>/Electronic Arts/The Sims 4/saves/**",
            "<winDocuments>/Klei/DoNotStarveTogether/**",
            "<winAppData>/StardewValley/Saves/**",
            "<winAppData>/Factorio/saves/*.zip",
            "<winAppData>/.minecraft/saves/**",
            "<winAppData>/Godot/app_userdata/Jeu/*",
            "<winLocalAppData>/Packages/Microsoft.MinecraftUWP_8wekyb3d8bbwe/LocalState/games/**",
            "<winLocalAppData>/FactoryGame/Saved/SaveGames/**",
            "<winLocalAppData>/Larian Studios/Baldur's Gate 3/PlayerProfiles/**",
            "<winLocalAppDataLow>/Team Cherry/Hollow Knight/*.dat",
            "<winLocalAppDataLow>/Team Cherry/Hollow Knight/user*.dat",
            "<winLocalAppDataLow>/Nolla_Games_Noita/save00/**",
            "<home>/.local/share/Celeste/Saves/*.celeste",
            "<home>/.local/share/Terraria/Players/*",
            "<home>/.config/unity3d/Team Cherry/Hollow Knight/*",
            "<home>/.config/StardewValley/Saves/**",
            "<home>/.local/share/godot/app_userdata/Jeu/*",
            "<xdgData>/Terraria/Players/*",
            "<xdgConfig>/unity3d/Team Cherry/Hollow Knight/*",
            "<xdgConfig>/Epic/FactoryGame/Saved/**",
            "<xdgData>/feral-interactive/Shadow of the Tomb Raider/**",
            "<root>/userdata/*/620/remote/*",
            "<root>/userdata/*/620/remote/**",
            "<root>/userdata/*/1145360/remote/*.sav",
            "<base>/*.sav",
            "<base>/save*.dat",
            "<base>/Save/*",
            "<base>/saves/**",
            "<base>/game/saves/**",
            "<winAppData>/Jeu/save*",
            "<winAppData>/Jeu/Save*",
            "<winAppData>/Jeu/s*",
            "<winAppData>/Jeu/*.sav*",
            "<winAppData>/Jeu/profile*.*",
            "<winAppData>/Jeu/*.dat",
            "<winAppData>/Jeu/*.ini",
            "<winAppData>/Jeu/*.json",
            "<winAppData>/Jeu/*.cfg",
            "<winAppData>/Jeu/*.data",
            "<winAppData>/Jeu/slot?",
            "<winAppData>/Jeu/*/x.sav",
            "<winDocuments>/Rockstar Games/GTA V/Profiles/*/SGTA*",
            "<winDocuments>/Paradox Interactive/Europa Universalis IV/save games/*.eu4",
            "<winDocuments>/Saved Games/Jeu/*",
            "<home>/Saved Games/CD Projekt Red/Cyberpunk 2077/**",
            "<winDocuments>/My Games/Jeu/Config/*.ini",
            "<winDocuments>/Jeu/data/*",
            "<winAppData>/Jeu/local/*",
            "<winAppData>/Jeu/startup.cfg",
            "<winProgramData>/Jeu/saves/*",
            "<winPublic>/Documents/Steam/CODEX/1234/remote/*",
            "<home>/.local/share/Steam/steamapps/compatdata/620/pfx/drive_c/users/steamuser/Documents/Jeu/*",
        ],
        &[Accepted],
    ));
    assert!(wrong.is_empty(), "{wrong:#?}");

    for (file, sensitive) in [
        ("<winLocalAppData>/Google/Chrome/User Data/Default/Login Data", true),
        ("<root>/userdata/123/config/localconfig.vdf", true),
        ("<winLocalAppData>/SaveSync/state.sqlite", true),
        ("<home>/snap/firefox/common/.mozilla/firefox/x", true),
        ("<winAppData>/Jeu/Saves/1.sav", false),
        ("<winAppData>/Jeu/Saves/save.so.1", true),
        ("<home>/.local/share/Celeste/Saves/0.celeste", false),
        ("<root>/userdata/1/620/remote/x", false),
    ] {
        assert_eq!(
            is_sensitive_path(&LogicalPath::parse(file).unwrap()),
            sensitive,
            "{file}"
        );
    }
}
