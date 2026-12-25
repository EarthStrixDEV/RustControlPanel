//! User Accounts — the signed-in user, and managing the local accounts on this PC.

use eframe::egui::Ui;

use crate::modules::Module;
use crate::modules::system::{field, form_note, lock_pc, ps_lit, shorten, sign_out};
use crate::sys::{self, Hive, Job, Loader};
use crate::ui_kit::*;

const LOGON_UI: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Authentication\LogonUI";
/// Well-known group SIDs; the group names are translated on non-English Windows.
const ADMINISTRATORS: &str = "S-1-5-32-544";
const USERS: &str = "S-1-5-32-545";

// ------------------------------------------------------------------ data

struct Identity {
    admin: bool,
    sid: String,
}

#[derive(Clone)]
struct Account {
    name: String,
    full_name: String,
    enabled: bool,
    last_logon: String,
    sid: String,
    built_in: bool,
}

impl Account {
    fn title(&self) -> String {
        if self.full_name.is_empty() || self.full_name == self.name {
            self.name.clone()
        } else {
            format!("{} ({})", self.full_name, self.name)
        }
    }
}

struct Member {
    group_sid: String,
    group: String,
    sid: String,
}

#[derive(Default)]
struct People {
    accounts: Vec<Account>,
    members: Vec<Member>,
    /// SIDs in use right now: the user running this app and the one signed in to the
    /// desktop (they differ when the app was started as another administrator).
    signed_in: Vec<String>,
}

impl People {
    fn in_group(&self, sid: &str, group: &str) -> bool {
        self.members.iter().any(|m| m.sid == sid && m.group_sid == group)
    }

    fn groups_of(&self, sid: &str) -> String {
        let names: Vec<&str> = self.members.iter().filter(|m| m.sid == sid).map(|m| m.group.as_str()).collect();
        if names.is_empty() { "None".into() } else { names.join(", ") }
    }

    fn is_signed_in(&self, sid: &str) -> bool {
        self.signed_in.iter().any(|s| s == sid)
    }

    /// True when nobody else could administer this PC without `sid`.
    fn is_last_admin(&self, sid: &str) -> bool {
        self.in_group(sid, ADMINISTRATORS)
            && !self.members.iter().any(|m| {
                m.group_sid == ADMINISTRATORS
                    && m.sid != sid
                    // Disabled local accounts cannot help; members we do not know are domain accounts.
                    && self.accounts.iter().find(|a| a.sid == m.sid).is_none_or(|a| a.enabled)
            })
    }
}

/// The name shown on the sign-in screen, if it belongs to the current user.
fn display_name(domain: &str, username: &str) -> String {
    let last = |name: &str| sys::reg_string(Hive::Machine, LOGON_UI, name).unwrap_or_default();
    if last("LastLoggedOnSAMUser").eq_ignore_ascii_case(&format!(r"{domain}\{username}")) {
        last("LastLoggedOnDisplayName").trim().to_string()
    } else {
        String::new()
    }
}

fn load_identity() -> Option<Identity> {
    // Claims also list the "deny only" Administrators group of a non-elevated admin.
    let out = sys::ps(
        "$i=[Security.Principal.WindowsIdentity]::GetCurrent();$i.User.Value;\
         [bool]($i.Claims|?{$_.Value -eq 'S-1-5-32-544'})",
    );
    let mut lines = out.lines().map(str::trim);
    let sid = lines.next().filter(|s| s.starts_with("S-"))?.to_string();
    Some(Identity { sid, admin: lines.next()?.eq_ignore_ascii_case("true") })
}

fn load_people() -> People {
    // Members come through ADSI: Get-LocalGroupMember fails for the whole group when one
    // member is a deleted or unreachable domain account.
    let out = sys::ps(
        "$c=[Globalization.CultureInfo]::InvariantCulture;\
         Get-LocalUser|%{$l='';if($_.LastLogon){$l=$_.LastLogon.ToString('d MMM yyyy',$c)};\
         ('user',$_.Name,$_.Enabled,$_.SID.Value,$l,$_.FullName) -join \"`t\"};\
         'me',[Security.Principal.WindowsIdentity]::GetCurrent().User.Value -join \"`t\";\
         $u=(Get-CimInstance Win32_ComputerSystem).UserName;\
         if($u){'me',(New-Object Security.Principal.NTAccount($u)).Translate([Security.Principal.SecurityIdentifier]).Value -join \"`t\"};\
         Get-LocalGroup|%{$g=$_;([ADSI]\"WinNT://$env:COMPUTERNAME/$($g.Name),group\").psbase.Invoke('Members')|%{\
         $b=$_.GetType().InvokeMember('objectSid','GetProperty',$null,$_,$null);\
         ('member',$g.SID.Value,$g.Name,(New-Object Security.Principal.SecurityIdentifier($b,0)).Value) -join \"`t\"}}",
    );
    let mut people = People::default();
    for line in out.lines() {
        let f: Vec<&str> = line.split('\t').map(str::trim).collect();
        match f[..] {
            ["user", name, enabled, sid, last_logon, full_name] if !name.is_empty() => {
                // Windows reserves relative IDs below 1000 for its own accounts.
                let rid = sid.rsplit('-').next().and_then(|rid| rid.parse::<u32>().ok());
                people.accounts.push(Account {
                    name: name.into(),
                    full_name: full_name.into(),
                    enabled: enabled.eq_ignore_ascii_case("true"),
                    last_logon: last_logon.into(),
                    sid: sid.into(),
                    built_in: rid.is_none_or(|rid| rid < 1000),
                });
            }
            ["me", sid] => people.signed_in.push(sid.into()),
            ["member", group_sid, group, sid] => people.members.push(Member {
                group_sid: group_sid.into(),
                group: group.into(),
                sid: sid.into(),
            }),
            _ => {}
        }
    }
    people.accounts.sort_by_key(|a| (a.built_in, !a.enabled, a.name.to_lowercase()));
    people
}

// ------------------------------------------------------------------ actions (run inside a Job)

/// Adds to a group; already being a member is fine.
fn add_to_group(group: &str, member: &str) -> String {
    format!(
        "try{{Add-LocalGroupMember -SID '{group}' -Member {member}}}\
         catch{{if($_.FullyQualifiedErrorId -notlike 'MemberExists*'){{throw}}}}"
    )
}

fn create_account(name: &str, full_name: &str, password: &str, admin: bool) -> Result<String, String> {
    let full = if full_name.is_empty() { String::new() } else { format!(" -FullName {}", ps_lit(full_name)) };
    let mut groups = add_to_group(USERS, "$u");
    if admin {
        groups.push(';');
        groups.push_str(&add_to_group(ADMINISTRATORS, "$u"));
    }
    // An account outside every group cannot sign in, so undo the creation if a group fails.
    sys::ps_elevated(&format!(
        "$p=ConvertTo-SecureString {} -AsPlainText -Force;\
         $u=New-LocalUser -Name {}{full} -Password $p;\
         try{{{groups}}}catch{{Remove-LocalUser -SID $u.SID;throw}}",
        ps_lit(password),
        ps_lit(name)
    ))
    .map(|_| format!("Account “{name}” created"))
}

fn set_password(sid: &str, name: &str, password: &str) -> Result<String, String> {
    sys::ps_elevated(&format!(
        "Set-LocalUser -SID {} -Password (ConvertTo-SecureString {} -AsPlainText -Force)",
        ps_lit(sid),
        ps_lit(password)
    ))
    .map(|_| format!("Password changed for “{name}”"))
}

fn set_admin(sid: &str, name: &str, admin: bool) -> Result<String, String> {
    let member = ps_lit(sid);
    let script = if admin {
        add_to_group(ADMINISTRATORS, &member)
    } else {
        // Join Users first so the account always keeps a group that can sign in.
        format!("{};Remove-LocalGroupMember -SID '{ADMINISTRATORS}' -Member {member}", add_to_group(USERS, &member))
    };
    sys::ps_elevated(&script).map(|_| {
        format!("“{name}” is now {}. It applies the next time they sign in.", if admin { "an administrator" } else { "a standard user" })
    })
}

fn set_enabled(sid: &str, name: &str, on: bool) -> Result<String, String> {
    let verb = if on { "Enable" } else { "Disable" };
    sys::ps_elevated(&format!("{verb}-LocalUser -SID {}", ps_lit(sid)))
        .map(|_| format!("“{name}” is now {}", if on { "enabled" } else { "disabled" }))
}

fn delete_account(sid: &str, name: &str) -> Result<String, String> {
    sys::ps_elevated(&format!("Remove-LocalUser -SID {}", ps_lit(sid))).map(|_| format!("Account “{name}” deleted"))
}

// ------------------------------------------------------------------ page

/// Everything that waits for a "yes" in the confirmation dialog.
enum Action {
    SetAdmin(Account, bool),
    /// The new password stays in the page until confirmed; it is never part of a dialog.
    SetPassword(Account),
    Disable(Account),
    Delete(Account),
    SignOut,
}

enum Click {
    /// Open or close the controls of one account (by SID).
    Manage(String),
    SetAdmin(Account, bool),
    SetPassword(Account),
    Enable(Account),
    Disable(Account),
    Delete(Account),
}

#[derive(Default)]
struct NewAccount {
    name: String,
    full_name: String,
    password: String,
    repeat: String,
    admin: bool,
}

impl NewAccount {
    fn problem(&self, people: &People, computer: &str) -> Option<&'static str> {
        let name = self.name.trim();
        if name.is_empty() {
            Some("Enter a user name")
        } else if name.chars().count() > 20 {
            Some("Use 20 characters or fewer for the user name")
        } else if name.contains(|c: char| c.is_control() || r#""/\[]:;|=,+*?<>@"#.contains(c)) {
            Some(r#"The user name cannot contain " / \ [ ] : ; | = , + * ? < > @"#)
        } else if name.ends_with('.') {
            Some("The user name cannot end with a period")
        } else if name.eq_ignore_ascii_case(computer) {
            Some("The user name must differ from the computer name")
        } else if people.accounts.iter().any(|a| a.name.to_lowercase() == name.to_lowercase()) {
            Some("An account with that name already exists")
        } else if self.password.is_empty() {
            Some("Enter a password")
        } else if self.password != self.repeat {
            Some("The passwords do not match")
        } else {
            None
        }
    }
}

pub struct Page {
    username: String,
    full_name: String,
    computer: String,
    /// Domain name when signed in with a work account; `None` for a local account.
    domain: Option<String>,
    identity: Loader<Option<Identity>>,
    people: Loader<People>,
    /// SID of the account whose controls are open.
    managing: Option<String>,
    password: String,
    adding: Option<NewAccount>,
    /// Name of the account the running job is creating.
    creating: Option<String>,
    job: Job,
    banner: Banner,
    confirm: Confirm<Action>,
}

pub fn new() -> Box<dyn Module> {
    let env = |name: &str| std::env::var(name).unwrap_or_default();
    let (username, computer, user_domain) = (env("USERNAME"), env("COMPUTERNAME"), env("USERDOMAIN"));
    Box::new(Page {
        full_name: display_name(&user_domain, &username),
        domain: (!user_domain.is_empty() && !user_domain.eq_ignore_ascii_case(&computer))
            .then_some(user_domain),
        username,
        computer,
        identity: Loader::new(load_identity),
        people: Loader::new(load_people),
        managing: None,
        password: String::new(),
        adding: None,
        creating: None,
        job: Job::default(),
        banner: Banner::default(),
        confirm: Confirm::default(),
    })
}

/// Controls shown under an account while it is open.
fn manage_rows(ui: &mut Ui, a: &Account, people: &People, password: &mut String, busy: bool) -> Option<Click> {
    let mut click = None;
    let admin = people.in_group(&a.sid, ADMINISTRATORS);
    let signed_in = people.is_signed_in(&a.sid);
    let last_admin = people.is_last_admin(&a.sid);

    row(ui, "Member of", &people.groups_of(&a.sid));

    // Taking rights away from yourself or the last administrator can lock everyone out.
    let locked = admin && (signed_in || last_admin);
    let desc = match (locked, signed_in) {
        (true, true) => "You are signed in with this account, so it stays an administrator",
        (true, false) => "This is the only administrator on this PC",
        _ => "Administrators can change settings for everyone",
    };
    row_with(ui, "Account type", desc, |ui| {
        ui.add_enabled_ui(!busy && !locked, |ui| {
            let mut index = admin as usize;
            if segmented(ui, &mut index, &["Standard", "Administrator"]) {
                click = Some(Click::SetAdmin(a.clone(), index == 1));
            }
        });
        admin_badge(ui);
    });

    if signed_in {
        row_with(ui, "Password", "Changing your own password needs the current one", |ui| {
            if button(ui, "Change password").clicked() {
                sys::open("ms-settings:signinoptions");
            }
        });
        return click;
    }

    row_with(ui, "New password", "", |ui| {
        ui.add_enabled_ui(!busy && !password.is_empty(), |ui| {
            if button(ui, "Set password").clicked() {
                click = Some(Click::SetPassword(a.clone()));
            }
        });
        field(ui, 170.0, |ui| _ = password_field(ui, password, "Password", 170.0));
        admin_badge(ui);
    });

    let desc = match (last_admin, a.enabled) {
        (true, _) => "This is the only administrator, so it cannot be disabled or deleted",
        (_, true) => "Disable blocks sign-in and keeps files. Delete removes the account.",
        (_, false) => "This account cannot sign in while it is disabled",
    };
    row_with(ui, "Remove access", desc, |ui| {
        ui.add_enabled_ui(!busy && !last_admin, |ui| {
            if danger_button(ui, "Delete").clicked() {
                click = Some(Click::Delete(a.clone()));
            }
        });
        if a.enabled {
            ui.add_enabled_ui(!busy && !last_admin, |ui| {
                if button(ui, "Disable").clicked() {
                    click = Some(Click::Disable(a.clone()));
                }
            });
        } else {
            ui.add_enabled_ui(!busy, |ui| {
                if button(ui, "Enable").clicked() {
                    click = Some(Click::Enable(a.clone()));
                }
            });
        }
        admin_badge(ui);
    });
    click
}

impl Page {
    fn your_account(&mut self, ui: &mut Ui) {
        // Local accounts keep their full name in the account list.
        if self.full_name.is_empty()
            && self.domain.is_none()
            && let Some(people) = self.people.get(ui)
            && let Some(me) = people.accounts.iter().find(|a| a.name.eq_ignore_ascii_case(&self.username))
        {
            self.full_name = me.full_name.clone();
        }

        section(ui, "Your account", |ui| {
            let identity = self.identity.get(ui);
            let title = if self.full_name.is_empty() { &self.username } else { &self.full_name };
            let subtitle = match &self.domain {
                Some(domain) => format!("Work account · {domain}"),
                None => format!("Account on {}", self.computer),
            };
            let p = pal(ui);
            item_row(ui, icons::USER_CIRCLE, title, &subtitle, |ui| match identity {
                Some(Some(id)) if id.admin => badge(ui, "Administrator", p.accent),
                Some(Some(_)) => badge(ui, "Standard user", p.text2),
                Some(None) => badge(ui, "Type unknown", p.text2),
                None => {
                    ui.spinner();
                }
            });
            row(ui, "User name", &self.username);
            if let Some(domain) = &self.domain {
                row(ui, "Domain", domain);
            }
            row(ui, "Computer", &self.computer);
            if let Some(Some(id)) = identity {
                row(ui, "Security ID (SID)", &id.sid);
            }
            let busy = self.job.busy();
            row_with(ui, "Session", "Lock and Switch user keep your apps running", |ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    if button(ui, &format!("{}  Sign out", icons::SIGN_OUT)).clicked() {
                        self.confirm.ask(
                            "Sign out?",
                            "All your apps will close. Save your work first; anything unsaved may be lost.",
                            "Sign out",
                            false,
                            Action::SignOut,
                        );
                    }
                });
                ui.add_enabled_ui(!busy, |ui| {
                    if button(ui, &format!("{}  Switch user", icons::USER_SWITCH)).clicked() {
                        self.job.start("Switching user…", || {
                            sys::run_result("tsdiscon.exe", &[]).map(|_| "Welcome back".into())
                        });
                    }
                });
                ui.add_enabled_ui(!busy, |ui| {
                    if button(ui, &format!("{}  Lock", icons::LOCK)).clicked() {
                        self.job.start("Locking…", lock_pc);
                    }
                });
            });
        });
        if let Some(Some(id)) = self.identity.get(ui) {
            hint(
                ui,
                if id.admin {
                    "Administrators can install apps and change settings for everyone on this PC."
                } else {
                    "Standard users can use most apps, but need an administrator to change settings for everyone."
                },
            );
        }
    }

    fn accounts(&mut self, ui: &mut Ui) {
        let busy = self.job.busy();
        let mut click = None;
        section(ui, "Accounts on this PC", |ui| {
            let p = pal(ui);
            let Some(people) = self.people.get(ui) else {
                loading(ui, "Reading local accounts…");
                return;
            };
            if people.accounts.is_empty() {
                empty_state(ui, icons::USERS, "No local accounts found");
                return;
            }
            for a in &people.accounts {
                let admin = people.in_group(&a.sid, ADMINISTRATORS);
                let mut sub = match (a.built_in, admin) {
                    (true, true) => "Built-in administrator, managed by Windows".to_string(),
                    (true, false) => "Built-in account, managed by Windows".to_string(),
                    (false, true) => "Administrator".to_string(),
                    (false, false) => "Standard user".to_string(),
                };
                if !a.last_logon.is_empty() {
                    sub.push_str(&format!(" · Last sign-in {}", a.last_logon));
                }
                // Without knowing who is signed in, the safeguards cannot work, so offer nothing.
                let manageable = !a.built_in && !people.signed_in.is_empty();
                let open = manageable && self.managing.as_deref() == Some(a.sid.as_str());
                let icon = if a.built_in { icons::USER_GEAR } else { icons::USER };
                item_row(ui, icon, &shorten(&a.title(), 44), &sub, |ui| {
                    if manageable {
                        let caret = if open { icons::CARET_UP } else { icons::CARET_DOWN };
                        if button(ui, &format!("Manage  {caret}")).clicked() {
                            click = Some(Click::Manage(a.sid.clone()));
                        }
                    }
                    if a.enabled {
                        badge(ui, "Enabled", p.green);
                    } else {
                        badge(ui, "Disabled", p.text2);
                    }
                    if people.is_signed_in(&a.sid) {
                        badge(ui, "You", p.accent);
                    }
                });
                if open {
                    click = manage_rows(ui, a, people, &mut self.password, busy).or(click.take());
                }
            }
        });
        if let Some(click) = click {
            self.handle(click);
        }
    }

    fn handle(&mut self, click: Click) {
        match click {
            Click::Manage(sid) => {
                self.password.clear();
                self.managing = if self.managing.as_deref() == Some(sid.as_str()) { None } else { Some(sid) };
            }
            Click::SetAdmin(a, true) => self.confirm.ask(
                "Make this person an administrator?",
                &format!("“{}” will be able to install apps, change settings and open files for everyone on this PC.", a.name),
                "Make administrator",
                false,
                Action::SetAdmin(a, true),
            ),
            Click::SetAdmin(a, false) => self.confirm.ask(
                "Change to a standard user?",
                &format!("“{}” will need an administrator's password to install apps or change settings for everyone.", a.name),
                "Change",
                false,
                Action::SetAdmin(a, false),
            ),
            Click::SetPassword(a) => self.confirm.ask(
                "Set a new password?",
                &format!(
                    "“{}” will have to use the new password. They lose access to files they encrypted and to passwords Windows saved for them.",
                    a.name
                ),
                "Set password",
                true,
                Action::SetPassword(a),
            ),
            Click::Enable(a) => {
                self.job.start(&format!("Enabling “{}”…", a.name), move || set_enabled(&a.sid, &a.name, true));
            }
            Click::Disable(a) => self.confirm.ask(
                "Disable this account?",
                &format!("“{}” will not be able to sign in until you enable the account again. Their files are kept.", a.name),
                "Disable",
                true,
                Action::Disable(a),
            ),
            Click::Delete(a) => self.confirm.ask(
                "Delete this account?",
                &format!(
                    "The account “{}” will be permanently deleted and cannot be recovered. Their folder in C:\\Users stays, but only an administrator can open it.",
                    a.name
                ),
                "Delete account",
                true,
                Action::Delete(a),
            ),
        }
    }

    fn run_action(&mut self, action: Action) {
        match action {
            Action::SetAdmin(a, admin) => {
                self.job.start(&format!("Changing “{}”…", a.name), move || set_admin(&a.sid, &a.name, admin));
            }
            Action::SetPassword(a) => {
                let password = std::mem::take(&mut self.password);
                self.job.start(&format!("Setting the password for “{}”…", a.name), move || {
                    set_password(&a.sid, &a.name, &password)
                });
            }
            Action::Disable(a) => {
                self.job.start(&format!("Disabling “{}”…", a.name), move || set_enabled(&a.sid, &a.name, false));
            }
            Action::Delete(a) => {
                self.job.start(&format!("Deleting “{}”…", a.name), move || delete_account(&a.sid, &a.name));
            }
            Action::SignOut => {
                self.job.start("Signing out…", sign_out);
            }
        }
    }

    fn add_account(&mut self, ui: &mut Ui) {
        let busy = self.job.busy();
        let Some(people) = self.people.get(ui) else { return };
        let (mut open, mut cancel, mut create) = (false, false, false);
        section(ui, "Add account", |ui| {
            let Some(form) = &mut self.adding else {
                open = item_row(ui, icons::USER_PLUS, "Add a local account", "For someone without a Microsoft or work account", |ui| {
                    button(ui, "Add account").clicked()
                });
                return;
            };
            row_with(ui, "User name", "Used to sign in, up to 20 characters", |ui| {
                field(ui, 220.0, |ui| _ = text_field(ui, &mut form.name, "User name", 220.0));
            });
            row_with(ui, "Full name", "Optional, shown on the sign-in screen", |ui| {
                field(ui, 220.0, |ui| _ = text_field(ui, &mut form.full_name, "Full name", 220.0));
            });
            row_with(ui, "Password", "", |ui| {
                field(ui, 220.0, |ui| _ = password_field(ui, &mut form.password, "Password", 220.0));
            });
            row_with(ui, "Repeat password", "", |ui| {
                field(ui, 220.0, |ui| _ = password_field(ui, &mut form.repeat, "Repeat password", 220.0));
            });
            toggle_row(ui, "Administrator", "Can install apps and change settings for everyone", &mut form.admin);
            let problem = form.problem(people, &self.computer);
            row_with(ui, "", "", |ui| {
                ui.add_enabled_ui(!busy && problem.is_none(), |ui| {
                    create = primary_button(ui, "Create account").clicked();
                });
                cancel = button(ui, "Cancel").clicked();
                admin_badge(ui);
                form_note(ui, problem);
            });
        });
        if open {
            self.adding = Some(NewAccount::default());
        } else if cancel {
            self.adding = None;
        } else if create && let Some(form) = &mut self.adding {
            let (name, full_name, admin) = (form.name.trim().to_string(), form.full_name.trim().to_string(), form.admin);
            // The names stay so a failed attempt can be corrected; the passwords never do.
            let password = std::mem::take(&mut form.password);
            form.repeat.clear();
            self.creating = Some(name.clone());
            self.job.start(&format!("Creating “{name}”…"), move || create_account(&name, &full_name, &password, admin));
        }
    }
}

impl Module for Page {
    fn ui(&mut self, ui: &mut Ui) {
        if let Some(result) = self.banner.track(ui, &mut self.job) {
            let created = self.creating.take().is_some();
            if result.is_ok() {
                self.people.reload(load_people);
                if created {
                    self.adding = None;
                }
            }
        }
        if let Some(action) = self.confirm.show(ui) {
            self.run_action(action);
        }

        self.your_account(ui);
        self.accounts(ui);
        self.add_account(ui);

        section(ui, "Related settings", |ui| {
            if nav_row(ui, icons::IDENTIFICATION_CARD, "Your info", "Account picture and Microsoft account") {
                sys::open("ms-settings:yourinfo");
            }
            if nav_row(ui, icons::KEY, "Sign-in options", "Password, PIN, fingerprint and face") {
                sys::open("ms-settings:signinoptions");
            }
            if nav_row(ui, icons::USERS_THREE, "Other users", "Add people with a Microsoft or work account") {
                sys::open("ms-settings:otherusers");
            }
            if nav_row(ui, icons::USER_LIST, "Advanced user accounts", "Classic account management (netplwiz)") {
                sys::spawn("netplwiz.exe", &[]);
            }
            if nav_row(ui, icons::VAULT, "Credential Manager", "Saved web and Windows passwords") {
                sys::control("Microsoft.CredentialManager");
            }
        });
    }
}
