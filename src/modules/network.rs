//! Network and Sharing Center: connection, IP and DNS settings, saved Wi-Fi networks,
//! adapters, sharing and connection checks.

use std::net::Ipv4Addr;
use std::time::Duration;

use eframe::egui::{Ui, vec2};

use crate::modules::Module;
use crate::sys::{self, Job, Loader};
use crate::ui_kit::*;

/// One `kind<TAB>field<TAB>…` line per object. These are the CIM classes behind
/// Get-NetConnectionProfile / Get-NetAdapter / Get-NetIPConfiguration; querying them
/// directly skips loading the cmdlet modules, which can take many seconds.
const SCRIPT: &str = "$t=[string][char]9;$net='root/StandardCimv2';\
    Get-CimInstance -Namespace $net MSFT_NetConnectionProfile|ForEach-Object{\
      'net',$_.InterfaceIndex,$_.InterfaceAlias,$_.Name,$_.NetworkCategory,$_.IPv4Connectivity,$_.IPv6Connectivity -join $t};\
    Get-CimInstance -Namespace $net MSFT_NetAdapter -Filter 'Hidden=FALSE'|ForEach-Object{\
      'nic',$_.InterfaceIndex,$_.Name,$_.InterfaceDescription,$_.InterfaceOperationalStatus,$_.State,\
      $_.NdisPhysicalMedium,$_.ReceiveLinkSpeed,@($_.NetworkAddresses)[0] -join $t};\
    Get-CimInstance Win32_NetworkAdapterConfiguration -Filter 'IPEnabled=TRUE'|ForEach-Object{\
      $c=$_;$a=@();for($i=0;$i -lt @($c.IPAddress).Count;$i++){\
        if($c.IPAddress[$i] -notmatch ':'){$a+=$c.IPAddress[$i]+'/'+$c.IPSubnet[$i]}};\
      $r=Get-ItemProperty ('HKLM:\\SYSTEM\\CurrentControlSet\\Services\\Tcpip\\Parameters\\Interfaces\\'+$c.SettingID);\
      'ip',$c.InterfaceIndex,($a -join ','),(@($c.DefaultIPGateway|Where-Object{$_ -notmatch ':'}) -join ','),\
      ($c.DNSServerSearchOrder -join ','),$c.DHCPEnabled,([string]$r.NameServer+[string]$r.ProfileNameServer) -join $t}";

/// Saved Wi-Fi networks, shared folders and the two sharing firewall groups.
/// Type 0 = an ordinary folder share (the hidden admin shares have the high bit set).
/// The rule groups are addressed by resource id because their display names are translated.
const EXTRA_SCRIPT: &str = "$t=[string][char]9;'@profiles';netsh wlan show profiles;'@wifi';netsh wlan show interfaces;'@rest';\
    Get-CimInstance Win32_Share -Filter 'Type=0'|ForEach-Object{'share',$_.Name,$_.Path,$_.Description -join $t};\
    $f=New-Object -ComObject HNetCfg.FwPolicy2;$m=[int]$f.CurrentProfileTypes;\
    if($f){'fw',$m,$f.IsRuleGroupEnabled($m,'@FirewallAPI.dll,-32752'),$f.IsRuleGroupEnabled($m,'@FirewallAPI.dll,-28502') -join $t}";

const DISCOVERY_GROUP: &str = "@FirewallAPI.dll,-32752";
const FILE_SHARING_GROUP: &str = "@FirewallAPI.dll,-28502";

const DNS_CUSTOM: usize = 4;
const DNS_OPTIONS: [&str; 5] =
    ["Automatic (DHCP)", "Cloudflare (1.1.1.1)", "Google (8.8.8.8)", "Quad9 (9.9.9.9)", "Custom"];
/// Same order as `DNS_OPTIONS[1..4]`.
const DNS_PRESETS: [[&str; 2]; 3] =
    [["1.1.1.1", "1.0.0.1"], ["8.8.8.8", "8.8.4.4"], ["9.9.9.9", "149.112.112.112"]];

/// Saved Wi-Fi networks shown before "Show all".
const WIFI_PREVIEW: usize = 6;

// ---------------------------------------------------------------- data

#[derive(Clone, Copy, PartialEq)]
enum Category {
    Public,
    Private,
    Domain,
}

struct Connection {
    index: u32,
    adapter: String,
    network: String,
    category: Category,
    online: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Medium {
    Wifi,
    Bluetooth,
    Ethernet,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Status {
    Up,
    Disconnected,
    Disabled,
    NotPresent,
}

struct Adapter {
    index: u32,
    name: String,
    description: String,
    status: Status,
    medium: Medium,
    speed: String,
    mac: String,
}

struct IpDetails {
    index: u32,
    /// IPv4 address and prefix length.
    ipv4: Vec<(String, u8)>,
    gateway: String,
    dns: Vec<String>,
    dhcp: bool,
    /// DNS servers were typed in rather than handed out by the network.
    dns_manual: bool,
}

#[derive(Default)]
struct Info {
    connections: Vec<Connection>,
    adapters: Vec<Adapter>,
    ip: Vec<IpDetails>,
}

struct WifiProfile {
    name: String,
    /// Installed by Group Policy: cannot be removed here.
    managed: bool,
}

struct Share {
    name: String,
    path: String,
    comment: String,
}

struct Sharing {
    /// Firewall profile bits in use right now: 1 domain, 2 private, 4 public.
    mask: u32,
    discovery: bool,
    files: bool,
}

#[derive(Default)]
struct Extra {
    wifi: Vec<WifiProfile>,
    wifi_current: Option<String>,
    shares: Vec<Share>,
    sharing: Option<Sharing>,
}

fn load() -> Info {
    parse(&sys::ps(SCRIPT))
}

fn parse(out: &str) -> Info {
    let mut info = Info::default();
    for line in out.lines() {
        let f: Vec<&str> = line.split('\t').map(str::trim).collect();
        let at = |i: usize| f.get(i).copied().unwrap_or_default();
        let list = |i: usize| -> Vec<String> {
            at(i).split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
        };
        let Ok(index) = at(1).parse::<u32>() else { continue };
        match at(0) {
            "net" => info.connections.push(Connection {
                index,
                adapter: or_dash(at(2)),
                network: or_dash(at(3)),
                category: match at(4) {
                    "1" => Category::Private,
                    "2" => Category::Domain,
                    _ => Category::Public,
                },
                // 4 = Internet, for IPv4 or IPv6
                online: at(5) == "4" || at(6) == "4",
            }),
            "nic" => info.adapters.push(Adapter {
                index,
                name: or_dash(at(2)),
                description: at(3).to_string(),
                // A disabled adapter also reports "not present", so check State first.
                status: match (at(4), at(5)) {
                    (_, "3") => Status::Disabled,
                    ("1", _) => Status::Up,
                    ("6", _) => Status::NotPresent,
                    _ => Status::Disconnected,
                },
                medium: match at(6) {
                    "1" | "9" => Medium::Wifi,
                    "10" => Medium::Bluetooth,
                    _ => Medium::Ethernet,
                },
                speed: format_speed(at(7)),
                mac: format_mac(at(8)),
            }),
            "ip" => info.ip.push(IpDetails {
                index,
                ipv4: list(2)
                    .iter()
                    .filter_map(|s| {
                        let (addr, mask) = s.split_once('/')?;
                        let mask: Ipv4Addr = mask.parse().ok()?;
                        Some((addr.to_string(), u32::from(mask).count_ones() as u8))
                    })
                    .collect(),
                gateway: list(3).into_iter().next().unwrap_or_default(),
                dns: list(4),
                dhcp: at(5).eq_ignore_ascii_case("true"),
                dns_manual: !at(6).is_empty(),
            }),
            _ => {}
        }
    }
    info.adapters.sort_by(|a, b| a.status.cmp(&b.status).then_with(|| a.name.cmp(&b.name)));
    info
}

fn load_extra() -> Extra {
    parse_extra(&sys::ps(EXTRA_SCRIPT))
}

fn parse_extra(out: &str) -> Extra {
    let mut extra = Extra::default();
    let (profiles, rest) = out.split_once("@wifi").unwrap_or((out, ""));
    let (wifi, rest) = rest.split_once("@rest").unwrap_or((rest, ""));

    // Two blocks, each under a dashed line: Group Policy networks, then the user's own.
    // Labels are translated, so rely on the shape "label : name" only.
    let mut block = 0;
    for line in profiles.lines() {
        if line.starts_with("---") {
            block += 1;
        } else if block > 0
            && let Some((_, name)) = line.split_once(" : ")
        {
            let name = name.trim();
            if !name.is_empty() && !extra.wifi.iter().any(|w| w.name == name) {
                extra.wifi.push(WifiProfile { name: name.to_string(), managed: block == 1 });
            }
        }
    }
    extra.wifi_current = parse_current_wifi(wifi);
    let current = extra.wifi_current.clone();
    extra.wifi.sort_by_key(|w| (Some(&w.name) != current.as_ref(), w.name.to_lowercase()));

    for line in rest.lines() {
        let f: Vec<&str> = line.split('\t').map(str::trim).collect();
        let at = |i: usize| f.get(i).copied().unwrap_or_default();
        match at(0) {
            "share" => extra.shares.push(Share {
                name: at(1).to_string(),
                path: at(2).to_string(),
                comment: at(3).to_string(),
            }),
            "fw" => {
                extra.sharing = at(1).parse().ok().filter(|m| *m != 0).map(|mask| Sharing {
                    mask,
                    discovery: at(2).eq_ignore_ascii_case("true"),
                    files: at(3).eq_ignore_ascii_case("true"),
                });
            }
            _ => {}
        }
    }
    extra
}

/// Name of the connected Wi-Fi profile from `netsh wlan show interfaces`.
fn parse_current_wifi(out: &str) -> Option<String> {
    let value = |key: &str| {
        out.lines()
            .filter_map(|l| l.split_once(" : "))
            .find(|(k, _)| k.trim() == key)
            .map(|(_, v)| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let ssid = value("SSID")?;
    Some(value("Profile").unwrap_or(ssid))
}

fn or_dash(s: &str) -> String {
    if s.is_empty() { "—".into() } else { s.to_string() }
}

fn format_speed(bits: &str) -> String {
    match bits.parse::<f64>() {
        Ok(b) if b >= 1e9 => format!("{} Gbps", (b / 1e8).round() / 10.0),
        Ok(b) if b >= 1e6 => format!("{} Mbps", (b / 1e6).round()),
        Ok(b) if b > 0.0 => format!("{} Kbps", (b / 1e3).round()),
        _ => "—".into(),
    }
}

/// `B8F7753B4DA4` → `B8-F7-75-3B-4D-A4`
fn format_mac(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    chars.chunks(2).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join("-")
}

fn adapter_icon(medium: Medium, up: bool) -> &'static str {
    match medium {
        Medium::Wifi if up => icons::WIFI_HIGH,
        Medium::Wifi => icons::WIFI_SLASH,
        Medium::Bluetooth => icons::BLUETOOTH,
        Medium::Ethernet => icons::NETWORK,
    }
}

// ---------------------------------------------------------------- actions

#[derive(Clone)]
struct StaticIp {
    address: Ipv4Addr,
    prefix: u8,
    gateway: Option<Ipv4Addr>,
}

enum Action {
    EnableAdapter { index: u32, name: String },
    DisableAdapter { index: u32, name: String },
    RenameAdapter { index: u32, new_name: String },
    SetCategory { index: u32, private: bool },
    /// Empty list = automatic.
    SetDns { index: u32, servers: Vec<String> },
    UseDhcp { index: u32 },
    SetStatic {
        index: u32,
        ip: StaticIp,
        /// Servers to pin because they came from DHCP and would vanish with it.
        keep_dns: Vec<String>,
        /// What to go back to if Windows rejects the new address (empty = DHCP).
        previous: Vec<(String, u8)>,
        previous_gateway: String,
    },
    RenewIp { adapter: String },
    FlushDns,
    ResetWinsock,
    ConnectWifi { name: String, adapter: String },
    DisconnectWifi { adapter: String },
    ForgetWifi { name: String },
    SetSharing { group: &'static str, mask: u32, on: bool, what: &'static str },
}

impl Action {
    fn progress(&self) -> String {
        match self {
            Self::EnableAdapter { name, .. } => format!("Turning on {name}…"),
            Self::DisableAdapter { name, .. } => format!("Turning off {name}…"),
            Self::RenameAdapter { .. } => "Renaming the adapter…".into(),
            Self::SetCategory { .. } => "Changing the network type…".into(),
            Self::SetDns { .. } => "Changing DNS servers…".into(),
            Self::UseDhcp { .. } => "Asking the network for an address…".into(),
            Self::SetStatic { .. } => "Applying the IP address…".into(),
            Self::RenewIp { .. } => "Renewing the IP address…".into(),
            Self::FlushDns => "Clearing the DNS cache…".into(),
            Self::ResetWinsock => "Resetting Winsock…".into(),
            Self::ConnectWifi { name, .. } => format!("Connecting to {name}…"),
            Self::DisconnectWifi { .. } => "Disconnecting…".into(),
            Self::ForgetWifi { name } => format!("Forgetting {name}…"),
            Self::SetSharing { what, .. } => format!("Changing {}…", what.to_lowercase()),
        }
    }

    /// Runs on the job thread.
    fn run(self) -> Result<String, String> {
        match self {
            Self::EnableAdapter { index, name } => sys::ps_elevated(&format!(
                "Get-NetAdapter -InterfaceIndex {index} | Enable-NetAdapter -Confirm:$false; Start-Sleep -Seconds 4"
            ))
            .map(|_| format!("{name} is on")),
            Self::DisableAdapter { index, name } => sys::ps_elevated(&format!(
                "Get-NetAdapter -InterfaceIndex {index} | Disable-NetAdapter -Confirm:$false; Start-Sleep -Seconds 1"
            ))
            .map(|_| format!("{name} is off")),
            Self::RenameAdapter { index, new_name } => sys::ps_elevated(&format!(
                "Get-NetAdapter -InterfaceIndex {index} | Rename-NetAdapter -NewName '{}'",
                sys::psq(&new_name)
            ))
            .map(|_| format!("Adapter renamed to {new_name}")),
            Self::SetCategory { index, private } => {
                let category = if private { "Private" } else { "Public" };
                sys::ps_elevated(&format!(
                    "Set-NetConnectionProfile -InterfaceIndex {index} -NetworkCategory {category}"
                ))
                .map(|_| format!("This is now a {} network", category.to_lowercase()))
            }
            Self::SetDns { index, servers } => sys::ps_elevated(&format!(
                "{}; Clear-DnsClientCache",
                dns_command(index, &servers)
            ))
            .map(|_| {
                if servers.is_empty() {
                    "DNS servers are automatic again".into()
                } else {
                    format!("Now using DNS {}", servers.join(", "))
                }
            }),
            Self::UseDhcp { index } => sys::ps_elevated(&format!(
                "{}\r\nSet-NetIPInterface -InterfaceIndex {index} -AddressFamily IPv4 -Dhcp Enabled\r\n\
                 Set-DnsClientServerAddress -InterfaceIndex {index} -ResetServerAddresses\r\n\
                 for ($n = 0; $n -lt 20; $n++) {{\r\n\
                   if (Get-NetIPAddress -InterfaceIndex {index} -AddressFamily IPv4 -PrefixOrigin Dhcp -ErrorAction SilentlyContinue) {{ break }}\r\n\
                   Start-Sleep -Milliseconds 500\r\n}}",
                clear_manual_ipv4(index)
            ))
            .map(|_| "The IP address is automatic again".into()),
            Self::SetStatic { index, ip, keep_dns, previous, previous_gateway } => {
                sys::ps_elevated(&static_ip_script(index, &ip, &keep_dns, &previous, &previous_gateway))
                    .map(|_| format!("IP address set to {}", ip.address))
            }
            Self::RenewIp { adapter } => renew_ip(&adapter),
            Self::FlushDns => flush_dns(),
            Self::ResetWinsock => {
                sys::ps_elevated(&native("netsh winsock reset")).map(|_| "Winsock was reset. Restart the PC to finish.".into())
            }
            Self::ConnectWifi { name, adapter } => {
                netsh_wlan(&["connect", &format!("name={name}"), &format!("interface={adapter}")])?;
                // netsh returns at once; wait until Windows really is on that network.
                for _ in 0..12 {
                    std::thread::sleep(Duration::from_secs(1));
                    if parse_current_wifi(&sys::ps("netsh wlan show interfaces")).as_deref() == Some(name.as_str()) {
                        return Ok(format!("Connected to {name}"));
                    }
                }
                Err(format!("Could not connect to {name}. It may be out of range."))
            }
            Self::DisconnectWifi { adapter } => {
                netsh_wlan(&["disconnect", &format!("interface={adapter}")])?;
                std::thread::sleep(Duration::from_secs(1));
                Ok("Wi-Fi disconnected".into())
            }
            Self::ForgetWifi { name } => {
                let arg = format!("name={name}");
                // Networks saved by another account may need administrator rights.
                netsh_wlan(&["delete", "profile", &arg]).or_else(|_| {
                    let quoted = sys::psq(&arg.replace('"', "\\\""));
                    sys::ps_elevated(&native(&format!("netsh wlan delete profile '{quoted}'")))
                })?;
                Ok(format!("{name} was forgotten"))
            }
            Self::SetSharing { group, mask, on, what } => {
                let value = if on { "$true" } else { "$false" };
                sys::ps_elevated(&format!(
                    "$f = New-Object -ComObject HNetCfg.FwPolicy2\r\n\
                     $f.EnableRuleGroup({mask}, '{group}', {value})\r\n\
                     if ($f.IsRuleGroupEnabled({mask}, '{group}') -ne {value}) {{ throw 'Windows kept the old setting. It may be managed by your organization.' }}"
                ))
                .map(|_| format!("{what} is {}", if on { "on" } else { "off" }))
            }
        }
    }
}

/// Wrap a console program so that a failing exit code becomes a PowerShell error.
fn native(command: &str) -> String {
    format!("$o = {command} | Out-String; if ($LASTEXITCODE -ne 0) {{ throw $o.Trim() }}; $o")
}

fn netsh_wlan(args: &[&str]) -> Result<String, String> {
    let mut all = vec!["wlan"];
    all.extend_from_slice(args);
    sys::run_result("netsh.exe", &all).map_err(|e| e.lines().next().unwrap_or("Wi-Fi command failed").to_string())
}

/// Clear the DNS resolver cache; asks for administrator rights only if Windows insists.
pub(super) fn flush_dns() -> Result<String, String> {
    sys::run_result("ipconfig.exe", &["/flushdns"])
        .or_else(|_| sys::ps_elevated("Clear-DnsClientCache"))
        .map(|_| "DNS cache cleared".into())
}

fn renew_ip(adapter: &str) -> Result<String, String> {
    if sys::run_result("ipconfig.exe", &["/release", adapter]).is_ok() {
        sys::run_result("ipconfig.exe", &["/renew", adapter])
            .map_err(|_| "The network did not hand out a new address. Try again or restart the router.".to_string())?;
    } else {
        // Not allowed as a standard user: do both steps elevated, always ending with a renew.
        let name = sys::psq(adapter);
        sys::ps_elevated(&format!(
            "ipconfig /release '{name}' | Out-Null\r\n{}",
            native(&format!("ipconfig /renew '{name}'"))
        ))?;
    }
    Ok("The IP address was renewed".into())
}

fn dns_command(index: u32, servers: &[String]) -> String {
    if servers.is_empty() {
        return format!("Set-DnsClientServerAddress -InterfaceIndex {index} -ResetServerAddresses");
    }
    let list = servers.iter().map(|s| format!("'{}'", sys::psq(s))).collect::<Vec<_>>().join(",");
    format!("Set-DnsClientServerAddress -InterfaceIndex {index} -ServerAddresses @({list})")
}

fn clear_manual_ipv4(index: u32) -> String {
    format!(
        "Get-NetRoute -InterfaceIndex {index} -DestinationPrefix '0.0.0.0/0' -ErrorAction SilentlyContinue | \
         Remove-NetRoute -Confirm:$false -ErrorAction SilentlyContinue\r\n\
         Get-NetIPAddress -InterfaceIndex {index} -AddressFamily IPv4 -ErrorAction SilentlyContinue | \
         Where-Object {{ $_.PrefixOrigin -in 'Manual','Dhcp' }} | \
         Remove-NetIPAddress -Confirm:$false -ErrorAction SilentlyContinue"
    )
}

/// Switch to a fixed address, and put the old configuration back if anything fails.
fn static_ip_script(
    index: u32,
    ip: &StaticIp,
    keep_dns: &[String],
    previous: &[(String, u8)],
    previous_gateway: &str,
) -> String {
    let clear = clear_manual_ipv4(index);
    let add = |address: &str, prefix: u8, gateway: &str| {
        let gw = if gateway.is_empty() {
            String::new()
        } else {
            format!(" -DefaultGateway '{}'", sys::psq(gateway))
        };
        format!(
            "New-NetIPAddress -InterfaceIndex {index} -IPAddress '{}' -PrefixLength {prefix}{gw} | Out-Null",
            sys::psq(address)
        )
    };
    let address = ip.address.to_string();
    let new = add(&address, ip.prefix, &ip.gateway.map(|g| g.to_string()).unwrap_or_default());
    let dns = if keep_dns.is_empty() { String::new() } else { dns_command(index, keep_dns) };
    let restore = if previous.is_empty() {
        format!("Set-NetIPInterface -InterfaceIndex {index} -AddressFamily IPv4 -Dhcp Enabled")
    } else {
        previous
            .iter()
            .enumerate()
            .map(|(i, (a, p))| add(a, *p, if i == 0 { previous_gateway } else { "" }))
            .collect::<Vec<_>>()
            .join("\r\n")
    };
    format!(
        "try {{\r\n\
         Set-NetIPInterface -InterfaceIndex {index} -AddressFamily IPv4 -Dhcp Disabled\r\n\
         {clear}\r\n{new}\r\n\
         Start-Sleep -Seconds 3\r\n\
         $a = Get-NetIPAddress -InterfaceIndex {index} -IPAddress '{address}'\r\n\
         if ($a.AddressState -eq 'Duplicate') {{ throw 'Another device already uses {address}. The old settings were restored.' }}\r\n\
         {dns}\r\n\
         }} catch {{\r\n\
         $why = $_.Exception.Message\r\n\
         {clear}\r\n{restore}\r\n\
         throw $why\r\n}}"
    )
}

// ---------------------------------------------------------------- page state

enum Out {
    Refresh,
    Run(Action),
    Ask { title: String, body: String, ok: &'static str, danger: bool, action: Action },
}

/// Editable fields; copied from the real settings when the page loads or an action finishes.
#[derive(Default)]
struct Form {
    /// Adapter whose IP settings are shown.
    adapter: Option<u32>,
    synced: bool,
    dns_choice: usize,
    dns1: String,
    dns2: String,
    /// 0 = automatic, 1 = manual
    ip_mode: usize,
    address: String,
    prefix: String,
    gateway: String,
    /// Adapter row that is expanded, and its name being edited.
    open_adapter: Option<u32>,
    new_name: String,
    show_all_wifi: bool,
}

impl Form {
    fn sync(&mut self, ip: &IpDetails) {
        self.synced = true;
        self.dns_choice = current_dns_choice(ip);
        let dns = |i: usize| if ip.dns_manual { ip.dns.get(i).cloned().unwrap_or_default() } else { String::new() };
        self.dns1 = dns(0);
        self.dns2 = dns(1);
        self.ip_mode = usize::from(!ip.dhcp);
        let (address, prefix) = ip.ipv4.first().cloned().unwrap_or_default();
        self.address = address;
        self.prefix = if prefix == 0 { "24".into() } else { prefix.to_string() };
        self.gateway = ip.gateway.clone();
    }

    /// Servers for the current choice, or why they are not valid.
    fn dns_servers(&self) -> Result<Vec<String>, &'static str> {
        match self.dns_choice {
            0 => Ok(Vec::new()),
            DNS_CUSTOM => {
                let mut servers = Vec::new();
                for (i, text) in [&self.dns1, &self.dns2].into_iter().enumerate() {
                    let text = text.trim();
                    if text.is_empty() && i == 1 {
                        continue;
                    }
                    let ip: Ipv4Addr = text.parse().map_err(|_| "Enter addresses such as 192.168.1.1")?;
                    if ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() {
                        return Err("That is not a server address");
                    }
                    servers.push(ip.to_string());
                }
                Ok(servers)
            }
            i => Ok(DNS_PRESETS[i - 1].map(String::from).to_vec()),
        }
    }

    fn static_ip(&self) -> Result<StaticIp, &'static str> {
        let address: Ipv4Addr =
            self.address.trim().parse().map_err(|_| "Enter an address such as 192.168.1.50")?;
        let prefix: u8 = self
            .prefix
            .trim()
            .parse()
            .ok()
            .filter(|p| (8..=30).contains(p))
            .ok_or("Prefix length must be between 8 and 30")?;
        let mask = u32::MAX << (32 - prefix);
        let usable = |ip: Ipv4Addr| {
            let host = u32::from(ip) & !mask;
            host != 0 && host != !mask
        };
        if address.is_loopback() || address.is_multicast() || address.octets()[0] == 0 || address.is_broadcast() {
            return Err("This address cannot be used for a PC");
        }
        if !usable(address) {
            return Err("This address is reserved in its network range");
        }
        let gateway = match self.gateway.trim() {
            "" => None,
            text => {
                let g: Ipv4Addr = text.parse().map_err(|_| "Enter a gateway such as 192.168.1.1, or leave it empty")?;
                if u32::from(g) & mask != u32::from(address) & mask {
                    return Err("The gateway must be in the same range as the address");
                }
                if g == address || !usable(g) {
                    return Err("This gateway address cannot be used");
                }
                Some(g)
            }
        };
        Ok(StaticIp { address, prefix, gateway })
    }
}

fn current_dns_choice(ip: &IpDetails) -> usize {
    if !ip.dns_manual {
        return 0;
    }
    DNS_PRESETS.iter().position(|p| ip.dns.iter().eq(p.iter())).map_or(DNS_CUSTOM, |i| i + 1)
}

/// A connection test with its own background job and inline result.
struct Test {
    job: Job,
    result: Option<Result<String, String>>,
}

impl Test {
    fn new() -> Self {
        Self { job: Job::default(), result: None }
    }

    fn row(&mut self, ui: &mut Ui, icon: &str, title: &str, desc: &str, ready: bool, script: impl FnOnce() -> String) {
        if let Some(r) = self.job.poll(ui.ctx()) {
            self.result = Some(r);
        }
        let desc = match &self.result {
            Some(Err(e)) => e.clone(),
            _ => desc.to_string(),
        };
        let busy = self.job.busy();
        let clicked = item_row(ui, icon, title, &desc, |ui| {
            let p = pal(ui);
            let clicked = enabled_button(ui, ready && !busy, "Test");
            match &self.result {
                _ if busy => {
                    ui.spinner();
                }
                Some(Ok(text)) => badge(ui, text, p.green),
                Some(Err(_)) => badge(ui, "Failed", p.red),
                None => {}
            }
            clicked
        });
        if clicked {
            let script = script();
            self.result = None;
            self.job.start(title, move || sys::ps_result(&script));
        }
    }
}

fn ping_script(host: &str) -> String {
    format!(
        "$p=New-Object Net.NetworkInformation.Ping;$ok=@();$why='';\
         foreach($n in 1..4){{$r=$p.Send('{}',2000);if($r.Status -eq 'Success'){{$ok+=$r.RoundtripTime}}else{{$why=[string]$r.Status}}}};\
         if($ok.Count -eq 0){{throw ('No reply ('+$why+')')}};\
         '{{0:n0}} ms, {{1}} of 4 replies' -f (($ok|Measure-Object -Average).Average),$ok.Count",
        sys::psq(host)
    )
}

const RESOLVE_SCRIPT: &str = "Import-Module DnsClient;$w=[Diagnostics.Stopwatch]::StartNew();\
    $r=Resolve-DnsName example.com -Type A -DnsOnly;$w.Stop();\
    if(-not ($r|Where-Object{$_.IPAddress})){throw 'The DNS server sent no address'};\
    '{0:n0} ms' -f $w.ElapsedMilliseconds";

pub struct Page {
    info: Loader<Info>,
    extra: Loader<Extra>,
    banner: Banner,
    job: Job,
    confirm: Confirm<Action>,
    form: Form,
    /// Reading the real state back after an action; `resync` = also refresh the edit fields.
    awaiting: bool,
    resync: bool,
    ping_gateway: Test,
    ping_internet: Test,
    resolve: Test,
}

pub fn new() -> Box<dyn Module> {
    Box::new(Page {
        info: Loader::new(load),
        extra: Loader::new(load_extra),
        banner: Banner::default(),
        job: Job::default(),
        confirm: Confirm::default(),
        form: Form::default(),
        awaiting: false,
        resync: false,
        ping_gateway: Test::new(),
        ping_internet: Test::new(),
        resolve: Test::new(),
    })
}

// ---------------------------------------------------------------- sections

/// `text_field` at its natural height; directly inside a row it would stretch to the row's height.
pub(super) fn field(ui: &mut Ui, text: &mut String, hint: &str, width: f32) {
    ui.allocate_ui(vec2(width + 16.0, 28.0), |ui| {
        ui.spacing_mut().interact_size.y = 18.0;
        text_field(ui, text, hint, width)
    });
}

fn enabled_button(ui: &mut Ui, enabled: bool, text: &str) -> bool {
    ui.add_enabled_ui(enabled, |ui| button(ui, text)).inner.clicked()
}

fn enabled_danger(ui: &mut Ui, enabled: bool, text: &str) -> bool {
    ui.add_enabled_ui(enabled, |ui| danger_button(ui, text)).inner.clicked()
}

fn enabled_primary(ui: &mut Ui, enabled: bool, text: &str) -> bool {
    ui.add_enabled_ui(enabled, |ui| primary_button(ui, text)).inner.clicked()
}

fn connection_section(ui: &mut Ui, info: &Info, extra: Option<&Extra>, refreshing: bool, busy: bool, out: &mut Vec<Out>) {
    section(ui, "Your connection", |ui| {
        let p = pal(ui);
        if info.connections.is_empty() {
            item_row(ui, icons::NETWORK_SLASH, "Not connected", "Connect to Wi-Fi or plug in a network cable", |ui| {
                badge(ui, "Offline", p.red);
            });
        }
        for c in &info.connections {
            let medium = info.adapters.iter().find(|a| a.index == c.index).map_or(Medium::Ethernet, |a| a.medium);
            let wifi = (medium == Medium::Wifi).then(|| extra?.wifi_current.as_deref()).flatten();
            let detail = match wifi.filter(|w| *w != c.network) {
                Some(w) => format!("{} · {w}", c.adapter),
                None => c.adapter.clone(),
            };
            item_row(ui, adapter_icon(medium, true), &c.network, &detail, |ui| {
                if wifi.is_some() && enabled_button(ui, !busy, "Disconnect") {
                    out.push(ask_disconnect(wifi.unwrap_or(&c.network), &c.adapter));
                }
                if c.online {
                    badge(ui, "Internet access", p.green);
                } else {
                    badge(ui, "No internet", p.orange);
                }
            });
            if c.category == Category::Domain {
                row_with(ui, "Network type", "Set by your organization, so it cannot be changed here", |ui| {
                    ui.colored_label(p.text2, "Domain network");
                });
            } else {
                let private = c.category == Category::Private;
                let desc = if private {
                    "Trusted: other devices here can find this PC"
                } else {
                    "Safest choice: this PC stays hidden from other devices"
                };
                row_with(ui, "Network type", desc, |ui| {
                    let mut choice = usize::from(private);
                    let changed = ui.add_enabled_ui(!busy, |ui| segmented(ui, &mut choice, &["Public", "Private"])).inner;
                    admin_badge(ui);
                    if changed {
                        out.push(Out::Run(Action::SetCategory { index: c.index, private: choice == 1 }));
                    }
                });
            }
        }
        row_with(ui, "Connection status", "", |ui| {
            if refreshing {
                ui.spinner();
                ui.colored_label(p.text2, "Checking…");
            } else if button(ui, "Refresh").clicked() {
                out.push(Out::Refresh);
            }
        });
    });
}

fn ask_disconnect(network: &str, adapter: &str) -> Out {
    Out::Ask {
        title: "Disconnect Wi-Fi?".into(),
        body: format!("This PC will leave “{network}”. Downloads, calls and remote sessions using it will stop."),
        ok: "Disconnect",
        danger: false,
        action: Action::DisconnectWifi { adapter: adapter.to_string() },
    }
}

fn ip_section(ui: &mut Ui, info: &Info, form: &mut Form, busy: bool, out: &mut Vec<Out>) {
    // Connected adapters with an address, the one that reaches the internet first.
    let mut up: Vec<(&Adapter, &IpDetails)> = info
        .adapters
        .iter()
        .filter(|a| a.status == Status::Up)
        .filter_map(|a| Some((a, info.ip.iter().find(|i| i.index == a.index)?)))
        .collect();
    up.sort_by_key(|(_, ip)| ip.gateway.is_empty());
    if up.is_empty() {
        return;
    }
    let mut selected = up.iter().position(|(a, _)| Some(a.index) == form.adapter).unwrap_or_else(|| {
        form.synced = false;
        0
    });

    section(ui, "IP and DNS settings", |ui| {
        if up.len() > 1 {
            let names: Vec<&str> = up.iter().map(|(a, _)| a.name.as_str()).collect();
            if dropdown_row(ui, "Adapter", "", &mut selected, &names) {
                form.synced = false;
            }
        }
        let (adapter, ip) = up[selected];
        form.adapter = Some(adapter.index);
        if !form.synced {
            form.sync(ip);
        }
        let domain = info.connections.iter().any(|c| c.index == adapter.index && c.category == Category::Domain);

        let addresses = ip.ipv4.iter().map(|(a, p)| format!("{a} / {p}")).collect::<Vec<_>>().join(", ");
        row(ui, "IPv4 address", &or_dash(&addresses));
        row(ui, "Default gateway", &or_dash(&ip.gateway));
        row(ui, "DNS servers in use", &or_dash(&ip.dns.join(", ")));
        ip_editor(ui, adapter, ip, form, busy, out);
        dns_editor(ui, adapter, ip, form, domain, busy, out);
    });
}

fn ip_editor(ui: &mut Ui, adapter: &Adapter, ip: &IpDetails, form: &mut Form, busy: bool, out: &mut Vec<Out>) {
    dropdown_row(
        ui,
        "IP address",
        "Automatic suits almost every network",
        &mut form.ip_mode,
        &["Automatic (DHCP)", "Manual"],
    );
    if form.ip_mode == 0 {
        if ip.dhcp {
            return;
        }
        row_with(ui, "Switch to automatic", "Replaces the fixed address and DNS servers", |ui| {
            if enabled_primary(ui, !busy, "Apply") {
                out.push(Out::Ask {
                    title: "Use an automatic address?".into(),
                    body: format!(
                        "The fixed address and DNS servers of “{}” will be removed. The connection may drop for a few seconds.",
                        adapter.name
                    ),
                    ok: "Use automatic",
                    danger: false,
                    action: Action::UseDhcp { index: adapter.index },
                });
            }
            admin_badge(ui);
        });
        return;
    }

    row_with(ui, "Address", "", |ui| field(ui, &mut form.address, "192.168.1.50", 200.0));
    row_with(ui, "Prefix length", "24 means subnet mask 255.255.255.0", |ui| field(ui, &mut form.prefix, "24", 48.0));
    row_with(ui, "Gateway", "", |ui| field(ui, &mut form.gateway, "192.168.1.1 (optional)", 200.0));
    let parsed = form.static_ip();
    let unchanged = !ip.dhcp
        && parsed.as_ref().is_ok_and(|s| {
            ip.ipv4.first().is_some_and(|(a, p)| *a == s.address.to_string() && *p == s.prefix)
                && ip.gateway == s.gateway.map(|g| g.to_string()).unwrap_or_default()
        });
    let note = match &parsed {
        Err(e) => *e,
        Ok(_) if unchanged => "This is the current address",
        Ok(_) => "If Windows rejects it, the old settings are restored",
    };
    row_with(ui, "Use this address", note, |ui| {
        if enabled_primary(ui, !busy && parsed.is_ok() && !unchanged, "Apply")
            && let Ok(new) = &parsed
        {
            let mut body = format!(
                "“{}” will use {} / {}. The connection may drop, and a wrong address leaves this PC offline until you switch back to Automatic.",
                adapter.name, new.address, new.prefix
            );
            if ip.ipv4.len() > 1 {
                body.push_str(&format!(" All {} current addresses will be replaced.", ip.ipv4.len()));
            }
            out.push(Out::Ask {
                title: "Use a fixed IP address?".into(),
                body,
                ok: "Apply",
                danger: true,
                action: Action::SetStatic {
                    index: adapter.index,
                    ip: new.clone(),
                    keep_dns: if ip.dns_manual { Vec::new() } else { ip.dns.clone() },
                    previous: if ip.dhcp { Vec::new() } else { ip.ipv4.clone() },
                    previous_gateway: ip.gateway.clone(),
                },
            });
        }
        admin_badge(ui);
        if enabled_button(ui, !busy, "Revert") {
            form.synced = false;
        }
    });
}

fn dns_editor(
    ui: &mut Ui,
    adapter: &Adapter,
    ip: &IpDetails,
    form: &mut Form,
    domain: bool,
    busy: bool,
    out: &mut Vec<Out>,
) {
    dropdown_row(ui, "DNS servers", "They translate web addresses into IP addresses", &mut form.dns_choice, &DNS_OPTIONS);
    if form.dns_choice == DNS_CUSTOM {
        row_with(ui, "Preferred server", "", |ui| field(ui, &mut form.dns1, "192.168.1.1", 200.0));
        row_with(ui, "Alternate server", "", |ui| field(ui, &mut form.dns2, "Optional", 200.0));
    }
    let servers = form.dns_servers();
    let changed = match &servers {
        Ok(s) if s.is_empty() => ip.dns_manual,
        Ok(s) => !ip.dns_manual || *s != ip.dns,
        Err(_) => true,
    };
    if !changed {
        return;
    }
    let note = match &servers {
        Err(e) => *e,
        Ok(_) if domain && form.dns_choice != 0 => "Company sites and sign-in may stop working with other servers",
        Ok(_) => "Takes effect immediately",
    };
    let revert = row_with(ui, "Change DNS servers", note, |ui| {
        if enabled_primary(ui, !busy && servers.is_ok(), "Apply")
            && let Ok(list) = &servers
        {
            let action = Action::SetDns { index: adapter.index, servers: list.clone() };
            if domain && !list.is_empty() {
                out.push(Out::Ask {
                    title: "Change DNS on a company network?".into(),
                    body: format!(
                        "“{}” will use {}. Company sites, shared drives and sign-in rely on your organization's own DNS servers and may stop working until you choose Automatic again.",
                        adapter.name,
                        list.join(" and ")
                    ),
                    ok: "Change DNS",
                    danger: true,
                    action,
                });
            } else {
                out.push(Out::Run(action));
            }
        }
        admin_badge(ui);
        enabled_button(ui, !busy, "Revert")
    });
    if revert {
        form.dns_choice = current_dns_choice(ip);
        if form.dns_choice == DNS_CUSTOM {
            form.synced = false;
        }
    }
}

fn wifi_section(ui: &mut Ui, extra: Option<&Extra>, adapter: Option<&Adapter>, form: &mut Form, busy: bool, out: &mut Vec<Out>) {
    // PCs without Wi-Fi do not need this card.
    let Some(adapter) = adapter else { return };
    section(ui, "Saved Wi-Fi networks", |ui| {
        let Some(extra) = extra else {
            loading(ui, "Looking for saved networks…");
            return;
        };
        if extra.wifi.is_empty() {
            empty_state(ui, icons::WIFI_SLASH, "No saved networks");
        }
        let limit = if form.show_all_wifi { usize::MAX } else { WIFI_PREVIEW };
        for w in extra.wifi.iter().take(limit) {
            let connected = extra.wifi_current.as_deref() == Some(w.name.as_str());
            let desc = if w.managed { "Added by your organization" } else { "" };
            item_row(ui, icons::WIFI_HIGH, &w.name, desc, |ui| {
                let p = pal(ui);
                // netsh treats * and ? as wildcards and could remove other networks too.
                let removable = !w.managed && !w.name.contains(['*', '?']);
                if removable && enabled_danger(ui, !busy, "Forget") {
                    let extra = if connected { " You are using it now, so Wi-Fi will disconnect." } else { "" };
                    out.push(Out::Ask {
                        title: "Forget this network?".into(),
                        body: format!(
                            "“{}” and its password will be removed from this PC. You will need the password to join again.{extra}",
                            w.name
                        ),
                        ok: "Forget",
                        danger: true,
                        action: Action::ForgetWifi { name: w.name.clone() },
                    });
                }
                if connected {
                    badge(ui, "Connected", p.green);
                } else if enabled_button(ui, !busy && adapter.status != Status::Disabled, "Connect") {
                    let action = Action::ConnectWifi { name: w.name.clone(), adapter: adapter.name.clone() };
                    out.push(match &extra.wifi_current {
                        Some(current) => Out::Ask {
                            title: format!("Switch to “{}”?", w.name),
                            body: format!("This PC will leave “{current}” first. If the new network is out of range you may be offline for a moment."),
                            ok: "Switch",
                            danger: false,
                            action,
                        },
                        None => Out::Run(action),
                    });
                }
            });
        }
        if extra.wifi.len() > WIFI_PREVIEW {
            let label = format!("{} saved networks", extra.wifi.len());
            row_with(ui, &label, "", |ui| {
                if button(ui, if form.show_all_wifi { "Show fewer" } else { "Show all" }).clicked() {
                    form.show_all_wifi = !form.show_all_wifi;
                }
            });
        }
    });
}

fn name_problem(name: &str, current: &Adapter, all: &[Adapter]) -> Option<&'static str> {
    let name = name.trim();
    if name.is_empty() {
        Some("Enter a name")
    } else if name.len() > 200 || name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|', '\t']) {
        Some("A name cannot contain \\ / : * ? \" < > |")
    } else if all.iter().any(|a| a.index != current.index && a.name.eq_ignore_ascii_case(name)) {
        Some("Another adapter already has this name")
    } else {
        None
    }
}

fn adapters_section(ui: &mut Ui, info: &Info, form: &mut Form, busy: bool, out: &mut Vec<Out>) {
    section(ui, "Network adapters", |ui| {
        if info.adapters.is_empty() {
            empty_state(ui, icons::NETWORK_SLASH, "No network adapters found");
        }
        for a in &info.adapters {
            let open = form.open_adapter == Some(a.index);
            let detail = match (a.description.is_empty(), a.mac.is_empty()) {
                (false, false) => format!("{} · {}", a.description, a.mac),
                (false, true) => a.description.clone(),
                _ => a.mac.clone(),
            };
            let up = a.status == Status::Up;
            item_row(ui, adapter_icon(a.medium, up), &a.name, &detail, |ui| {
                let p = pal(ui);
                if button(ui, if open { "Close" } else { "Manage" }).clicked() {
                    form.open_adapter = (!open).then_some(a.index);
                    form.new_name = a.name.clone();
                }
                match a.status {
                    Status::Up => badge(ui, "Connected", p.green),
                    Status::Disconnected => badge(ui, "Disconnected", p.text2),
                    Status::Disabled => badge(ui, "Disabled", p.orange),
                    Status::NotPresent => badge(ui, "Not present", p.text2),
                }
                // The speed Windows reports for an idle adapter is meaningless.
                if up {
                    ui.colored_label(p.text2, &a.speed);
                }
            });
            if open {
                adapter_actions(ui, a, info, form, busy, out);
            }
        }
    });
}

fn adapter_actions(ui: &mut Ui, a: &Adapter, info: &Info, form: &mut Form, busy: bool, out: &mut Vec<Out>) {
    let problem = name_problem(&form.new_name, a, &info.adapters);
    let same = form.new_name.trim() == a.name;
    row_with(ui, "Name", problem.unwrap_or_default(), |ui| {
        if enabled_button(ui, !busy && problem.is_none() && !same, "Rename") {
            out.push(Out::Run(Action::RenameAdapter { index: a.index, new_name: form.new_name.trim().to_string() }));
        }
        admin_badge(ui);
        field(ui, &mut form.new_name, "Adapter name", 200.0);
    });
    if a.status == Status::Disabled {
        row_with(ui, "Turn on this adapter", "", |ui| {
            if enabled_primary(ui, !busy, "Enable") {
                out.push(Out::Run(Action::EnableAdapter { index: a.index, name: a.name.clone() }));
            }
            admin_badge(ui);
        });
    } else if a.status != Status::NotPresent {
        let in_use = info.connections.iter().any(|c| c.index == a.index);
        let desc = if in_use { "You are using it now: turning it off disconnects this PC" } else { "" };
        row_with(ui, "Turn off this adapter", desc, |ui| {
            if enabled_danger(ui, !busy, "Disable") {
                let mut body = format!("“{}” will stop working until you enable it here again.", a.name);
                if in_use {
                    body.push_str(
                        " Warning: it carries your current connection. This PC will go offline right away, and a remote session would be cut off.",
                    );
                }
                out.push(Out::Ask {
                    title: format!("Disable “{}”?", a.name),
                    body,
                    ok: "Disable",
                    danger: true,
                    action: Action::DisableAdapter { index: a.index, name: a.name.clone() },
                });
            }
            admin_badge(ui);
        });
    }
    row_with(ui, "Status and properties", "Protocols, IPv6 and driver settings", |ui| {
        if button(ui, "Open in Windows").clicked() {
            sys::open("ncpa.cpl");
        }
    });
}

fn sharing_section(ui: &mut Ui, extra: Option<&Extra>, busy: bool, out: &mut Vec<Out>) {
    section(ui, "Sharing", |ui| {
        let Some(extra) = extra else {
            loading(ui, "Checking sharing settings…");
            return;
        };
        if let Some(s) = &extra.sharing {
            let items = [
                ("Network discovery", "Find other devices, and let them find this PC", DISCOVERY_GROUP, s.discovery),
                ("File and printer sharing", "Let others open your shared folders and printers", FILE_SHARING_GROUP, s.files),
            ];
            for (what, desc, group, state) in items {
                row_with(ui, what, desc, |ui| {
                    let mut on = state;
                    let changed = ui.add_enabled_ui(!busy, |ui| toggle(ui, &mut on).changed()).inner;
                    admin_badge(ui);
                    if !changed {
                        return;
                    }
                    let action = Action::SetSharing { group, mask: s.mask, on, what };
                    out.push(if on && s.mask & 4 != 0 {
                        Out::Ask {
                            title: format!("Turn on {} on a public network?", what.to_lowercase()),
                            body: "Strangers on this network could see this PC. Only do this on a network you trust.".into(),
                            ok: "Turn on",
                            danger: true,
                            action,
                        }
                    } else {
                        Out::Run(action)
                    });
                });
            }
        }
        for s in &extra.shares {
            let desc = if s.comment.is_empty() { s.path.clone() } else { format!("{} · {}", s.path, s.comment) };
            item_row(ui, icons::FOLDER_USER, &s.name, &desc, |ui| {
                if !s.path.is_empty() && button(ui, "Open").clicked() {
                    sys::spawn("explorer.exe", &[&s.path]);
                }
            });
        }
        if extra.shares.is_empty() {
            row(ui, "Shared folders", "None");
        }
    });
    let where_ = match extra.and_then(|e| e.sharing.as_ref()).map(|s| s.mask) {
        Some(m) if m & 1 != 0 => "domain",
        Some(m) if m & 2 != 0 => "private",
        Some(_) => "public",
        None => return,
    };
    hint(ui, &format!("These switches apply to {where_} networks, the type you are on now."));
}

fn repair_section(ui: &mut Ui, info: &Info, form: &Form, busy: bool, out: &mut Vec<Out>) {
    section(ui, "Repair", |ui| {
        row_with(ui, "Clear DNS cache", "Fixes sites that recently moved to a new address", |ui| {
            if enabled_button(ui, !busy, "Clear") {
                out.push(Out::Run(Action::FlushDns));
            }
        });
        let adapter = info.adapters.iter().find(|a| Some(a.index) == form.adapter && a.status == Status::Up);
        let dhcp = info.ip.iter().any(|i| Some(i.index) == form.adapter && i.dhcp);
        if let Some(a) = adapter.filter(|_| dhcp) {
            row_with(ui, "Renew IP address", &format!("Asks the network for a new address for {}", a.name), |ui| {
                if enabled_button(ui, !busy, "Renew") {
                    out.push(Out::Ask {
                        title: "Renew the IP address?".into(),
                        body: format!("“{}” will be offline for a few seconds while it gets a new address. Calls and remote sessions may drop.", a.name),
                        ok: "Renew",
                        danger: false,
                        action: Action::RenewIp { adapter: a.name.clone() },
                    });
                }
            });
        }
        row_with(ui, "Reset Winsock", "For when nothing connects even though the network is fine", |ui| {
            if enabled_danger(ui, !busy, "Reset") {
                out.push(Out::Ask {
                    title: "Reset Winsock?".into(),
                    body: "Windows' network component goes back to its original state. VPN or security software that plugs into it may need to be reinstalled. Restart the PC afterwards.".into(),
                    ok: "Reset",
                    danger: true,
                    action: Action::ResetWinsock,
                });
            }
            admin_badge(ui);
        });
    });
}

impl Page {
    fn test_section(&mut self, ui: &mut Ui, gateway: Option<&str>) {
        section(ui, "Test your connection", |ui| {
            let desc = match gateway {
                None => "Checking…".into(),
                Some("") => "No router address found".into(),
                Some(g) => format!("Your router or gateway at {g}"),
            };
            let gateway = gateway.unwrap_or_default();
            self.ping_gateway.row(ui, icons::HARD_DRIVES, "Ping gateway", &desc, !gateway.is_empty(), || ping_script(gateway));
            self.ping_internet.row(ui, icons::GLOBE, "Ping internet", "A public server at 1.1.1.1", true, || ping_script("1.1.1.1"));
            self.resolve.row(ui, icons::SIGNPOST, "Resolve DNS", "Looks up example.com with your DNS server", true, || {
                RESOLVE_SCRIPT.to_string()
            });
        });
    }

    fn reload(&mut self) {
        self.info.reload(load);
        self.extra.reload(load_extra);
    }

    fn handle(&mut self, out: Out) {
        match out {
            Out::Refresh => self.reload(),
            Out::Run(action) => self.start(action),
            Out::Ask { title, body, ok, danger, action } => self.confirm.ask(&title, &body, ok, danger, action),
        }
    }

    fn start(&mut self, action: Action) {
        let label = action.progress();
        self.job.start(&label, move || action.run());
    }
}

fn related_section(ui: &mut Ui) {
    section(ui, "Related settings", |ui| {
        if nav_row(ui, icons::PLUGS_CONNECTED, "Change adapter settings", "View and configure each network connection") {
            sys::open("ncpa.cpl");
        }
        if nav_row(ui, icons::SHARE_NETWORK, "Advanced sharing settings", "Network discovery, file and printer sharing") {
            sys::spawn("control.exe", &["/name", "Microsoft.NetworkAndSharingCenter", "/page", "Advanced"]);
        }
        if nav_row(ui, icons::FOLDERS, "Shared folders", "See who is connected and stop sharing a folder") {
            sys::open("fsmgmt.msc");
        }
        if nav_row(ui, icons::GLOBE, "Network & internet", "All network settings and data usage") {
            sys::open("ms-settings:network-status");
        }
        if nav_row(ui, icons::WIFI_HIGH, "Wi-Fi", "Choose a new network to join") {
            sys::open("ms-settings:network-wifi");
        }
        if nav_row(ui, icons::WRENCH, "Network troubleshooter", "Find and fix connection problems") {
            sys::open("ms-settings:troubleshoot");
        }
        if nav_row(ui, icons::WALL, "Windows Firewall", "Control which apps can use the network") {
            sys::control("Microsoft.WindowsFirewall");
        }
    });
}

impl Module for Page {
    fn ui(&mut self, ui: &mut Ui) {
        if let Some(result) = self.banner.track(ui, &mut self.job) {
            // Even a failed action can have changed something, so always read the real state.
            self.reload();
            self.awaiting = true;
            self.resync = result.is_ok();
        }
        if let Some(action) = self.confirm.show(ui) {
            self.start(action);
        }

        let mut out = Vec::new();
        self.info.get(ui);
        self.extra.get(ui);
        let refreshing = self.info.is_loading();
        if self.awaiting && !refreshing && !self.extra.is_loading() {
            self.awaiting = false;
            // Typed values survive a failed or cancelled action.
            if self.resync {
                self.form.synced = false;
                self.form.open_adapter = None;
            }
        }
        // While old values are still on screen after an action, a second action would be based on them.
        let busy = self.job.busy() || self.awaiting;
        let extra = self.extra.get(ui);
        let mut gateway = None;
        if let Some(info) = self.info.get(ui) {
            let form = &mut self.form;
            connection_section(ui, info, extra, refreshing, busy, &mut out);
            ip_section(ui, info, form, busy, &mut out);
            let ip = info.ip.iter().find(|i| Some(i.index) == form.adapter);
            gateway = Some(ip.map(|i| i.gateway.clone()).unwrap_or_default());
        } else {
            section(ui, "Your connection", |ui| loading(ui, "Checking your network…"));
        }
        self.test_section(ui, gateway.as_deref());

        let extra = self.extra.get(ui);
        if let Some(info) = self.info.get(ui) {
            let form = &mut self.form;
            let wifi = info.adapters.iter().find(|a| a.medium == Medium::Wifi);
            wifi_section(ui, extra, wifi, form, busy, &mut out);
            adapters_section(ui, info, form, busy, &mut out);
            sharing_section(ui, extra, busy, &mut out);
            repair_section(ui, info, form, busy, &mut out);
        }
        related_section(ui);

        for o in out {
            self.handle(o);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(address: &str, prefix: &str, gateway: &str) -> Form {
        Form { address: address.into(), prefix: prefix.into(), gateway: gateway.into(), ..Default::default() }
    }

    #[test]
    fn static_ip_is_validated() {
        assert!(form("192.168.1.50", "24", "192.168.1.1").static_ip().is_ok());
        assert!(form("192.168.1.50", "24", "").static_ip().is_ok());
        for (a, p, g) in [
            ("192.168.1", "24", ""),
            ("192.168.1.0", "24", ""),
            ("192.168.1.255", "24", ""),
            ("127.0.0.1", "8", ""),
            ("192.168.1.50", "33", ""),
            ("192.168.1.50", "24", "10.0.0.1"),
            ("192.168.1.50", "24", "192.168.1.50"),
        ] {
            assert!(form(a, p, g).static_ip().is_err(), "{a}/{p} via {g}");
        }
    }

    #[test]
    fn saved_networks_are_parsed() {
        let out = "\r\nProfiles on interface Wi-Fi:\r\n\r\nGroup policy profiles (read only)\r\n----\r\n    Office : CORP\r\n\r\n\
                   User profiles\r\n----\r\n    All User Profile     : Home : 5G\r\n@wifi\r\n    AP BSSID : x\r\n    SSID : Home : 5G\r\n@rest\r\nfw\t2\tTrue\tFalse";
        let e = parse_extra(out);
        assert_eq!(e.wifi_current.as_deref(), Some("Home : 5G"));
        assert_eq!(e.wifi.iter().map(|w| (w.name.as_str(), w.managed)).collect::<Vec<_>>(), [("Home : 5G", false), ("CORP", true)]);
        assert!(e.sharing.is_some_and(|s| s.mask == 2 && s.discovery && !s.files));
    }
}
