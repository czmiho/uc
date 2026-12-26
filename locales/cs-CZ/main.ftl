# České texty.
# General
ok = OK
cancel = Zrušit
save = Uložit
delete = Smazat
rename = Přejmenovat
skip = Přeskočit
skip-all = Přeskočit vše
retry = Zkusit znovu
stop = Zastavit
undo = Zpět
next = Další
change = Změnit
reset = Výchozí
file = Soubor
filter = Filtr
mask = Maska
regex = Regulární výraz
warnings = Upozornění:
presets = Předvolby
preset-name-missing = Zadejte název předvolby.
loading = Načítání…
invalid-value = Tato hodnota není platná.
not-found = Nic nenalezeno.
case-sensitive = Rozlišovat velikost písmen
ignore-case = Ignorovat velikost písmen
follow-links = Následovat symbolické odkazy
files = { $count ->
    [one] { $count } soubor
    [few] { $count } soubory
   *[other] { $count } souborů
}
and-more = … a další ({ $count })
invalid-date = „{ $text }“ není datum. Použijte RRRR-MM-DD nebo RRRR-MM-DD HH:MM.
no-terminal-here = Na tomto místě nelze otevřít terminál.
no-commands-here = Příkazy se spouštějí jen v adresářích tohoto počítače a tento panel ukazuje jiné místo. Váš příkaz zůstal zapsaný.
config-broken = Nastavení nelze načíst, použije se výchozí. Soubor zůstane beze změny, dokud nastavení neuložíte.
    { $error }

# Main menu
menu-files = &Soubory
menu-mark = &Označit
menu-commands = &Příkazy
menu-net = S&íť
menu-show = &Zobrazit
menu-options = &Konfigurace
menu-help = &Nápověda

# Panels
column-name = Název
column-ext = Příp.
column-size = Velikost
column-date = Datum
column-attr = Atributy
dir-mark = <DIR>
branch-mark = [včetně podadresářů]
free-of = volných { $free } z { $total }
volume-eject = Vysunout
volume-disconnect = Odpojit
ejected = { $name } můžete odebrat.
eject-failed = { $name } nejde odebrat
disk-gone = { $path }: disk už není připojený.
status-line = { $bytes } / { $all } v { $files } / { $allfiles } souborech, { $dirs } / { $alldirs } adresářů
quick-search = Hledat: { $text }
history-empty = Zatím žádné jiné adresáře
about-text = Ultimate Commander { $version }
    Dvoupanelový správce souborů pro Linux, macOS a Windows.
    Licence GNU GPL, verze 2 nebo novější. Ikony: Lucide (ISC).
hotlist-add = Přidat aktuální adresář…
hotlist-remove = Odebrat aktuální adresář
hotlist-name = Název v seznamu
tab-lock = Zamknout záložku
tab-close-others = Zavřít ostatní záložky
jobs-running = { $count ->
    [one] { $count } běžící operace
    [few] { $count } běžící operace
   *[other] { $count } běžících operací
}
mask-dirs = I adresáře
quit-title = Ukončit
quit-edited = Tyto soubory jste tu změnili, ale nenahráli zpět:
quit-running = { $count ->
    [one] { $count } operace se soubory ještě běží.
    [few] { $count } operace se soubory ještě běží.
   *[other] { $count } operací se soubory ještě běží.
}
quit-cancel-jobs = Zrušit je a ukončit

# File operations
queue = Do fronty
background = Na pozadí
on-conflict = Když cíl existuje:
overwrite = Přepsat
overwrite-all = Přepsat vše
overwrite-older = Přepsat všechny starší
rename-all = Přejmenovat vše
policy-ask = Zeptat se
policy-older = Přepsat starší
policy-rename = Přejmenovat
copy-to = Kopírovat { $what } do:
move-to = Přesunout { $what } do:
verify-copy = Ověřit zkopírované soubory
copy-security = Kopírovat oprávnění NTFS
copy-access = Kopírovat přístupová práva (ACL)
keep-structure = Zachovat adresářovou strukturu
no-trash-here = Tento disk nemá koš.
delete-to-trash = Přesunout { $what } do koše?
delete-forever = Trvale smazat { $what }? Nelze to vzít zpět.
make-dir-help = Nový adresář; a/b vytvoří vnořené, a|b několik:
conflict-exists = Cíl už existuje:
conflict-changed = Od chvíle, kdy jste soubor otevřeli, ho tam někdo změnil:
conflict-new-name = Nový název:
archive-read-only = Měnit lze jen archivy ZIP.
pack-to = Sbalit { $what } do:
pack-kind = Formát:
pack-level = Komprese:
level-store = Žádná
level-fast = Rychlá
level-normal = Normální
level-best = Nejlepší
pack-password = Heslo (ZIP a 7z, nepovinné):
pack-no-password = Heslo mohou mít jen archivy ZIP a 7z.
pack-overwrite = Nahradit existující archiv
pack-move = Přesunout do archivu (sbalené soubory smazat)
unpack-to = Rozbalit { $what } do:
unpack-own-dir = Každý archiv do vlastního adresáře
unpack-password = Heslo, pokud ho archiv má:
archive-password = Heslo archivu
archive-encrypted = { $name } je chráněn heslem.
wrong-password = Nesprávné heslo pro { $name }.
password = Heslo
checksum-kind = Algoritmus:
checksum-to = Kontrolní součty, { $what } (přípona se doplní):
not-a-checksum-file = Vyberte soubor s kontrolními součty (.md5, .sha256, …).
sums-ok = { $count ->
    [one] { $count } soubor ověřen, vše je v pořádku.
    [few] { $count } soubory ověřeny, vše je v pořádku.
   *[other] { $count } souborů ověřeno, vše je v pořádku.
}
sums-bad = { $bad } z { $count } souborů neprošlo:
sum-mismatch = { $name }: jiný obsah
sum-unreadable = { $name }: { $error }
no-permissions-here = Zde nelze měnit oprávnění.
permissions-octal = Oprávnění (osmičkově):
values-differ = (různé)
file-owner = Vlastník
file-group = Skupina
file-others = Ostatní
may-read = Číst
may-write = Zapisovat
may-execute = Spouštět
special-bits = Zvláštní
invalid-octal = Zadejte tři nebo čtyři číslice od 0 do 7.
owner-needs-root = Vlastníka a cizí skupinu může nastavit jen správce systému.
set-modified = Změnit datum a čas:
time-now = Nyní
apply-to-all = Soubory i adresáře
apply-to-files = Jen soubory
apply-to-dirs = Jen adresáře
apply-exact = Nastavit všechny zobrazené hodnoty, nejen změněné
as-administrator = Provést jako správce systému (zeptá se na heslo)
nothing-changes = Nic se nezmění.
nothing-chosen = Není s čím pracovat. Označte soubory, nebo na některý najeďte kurzorem.
same-directories = Oba panely ukazují tentýž adresář.
will-change = Změní se: { $what }
dos-readonly = Jen pro čtení
dos-hidden = Skrytý
file-locked = Uzamčený
dos-system = Systémový
dos-archive = K archivaci
dos-compressed = Komprimovaný
access-full = Úplné řízení
access-modify = Změny
access-read-execute = Čtení a spouštění
access-read = Čtení
access-write = Zápis
access-special = Zvláštní
access-denied = Odepřeno: { $what }
access-inherited = zděděno
access-reset = Jen práva z nadřazeného adresáře
access-edit = Upravit práva…
permissions-deep = Včetně podadresářů
upload = Nahrát
edit-read-only = Do archivu nejde ukládat přímo. Změněný soubor zůstane zde: { $copy }
upload-changed-title = Soubor byl změněn
upload-changed = Uložit změněný soubor zpět do { $path }?

# Jobs
job-copy = Kopírování: { $what }
job-move = Přesun: { $what }
job-delete = Mazání: { $what }
job-pack = Balení: { $what }
job-unpack = Rozbalování: { $what }
job-checksum = Kontrolní součty: { $what }
job-verify = Ověřování: { $what }
job-permissions = Oprávnění: { $what }
job-fetch = Stahování: { $name }
job-upload = Nahrávání: { $name }
job-search = Hledání: { $what }
job-compare = Porovnání { $left } a { $right }
job-sync = Synchronizace { $left } a { $right }
job-waiting = { $title }: čeká na odpověď. Klepněte pro rozhodnutí.
job-warnings = { $title }: upozornění
job-done = { $title }: hotovo
job-done-warnings = { $title }: hotovo, upozornění: { $count }
progress-files = { $done } / { $total } souborů, { $bytes } / { $all }
progress-left = zbývá { $time }
pause = Pozastavit
resume = Pokračovat
state-paused = Pozastaveno
state-queued = Ve frontě
state-running = Běží
state-waiting = Čeká na odpověď
state-done = Hotovo
state-failed = Selhalo: { $error }
state-cancelled = Zrušeno
speed-limit = Omezení rychlosti
speed-limit-help = Bajtů za sekundu, například 500K nebo 10M; prázdné = bez omezení:
clear-finished = Odebrat dokončené
no-jobs = Žádné operace se soubory.
decide = Rozhodnout…
move-up = Posunout nahoru
move-down = Posunout dolů
start-now = Spustit hned

# Servers
connect = Připojit
connection = Připojení
connection-new = Nové…
connection-edit = Upravit…
connection-copy = Duplikovat…
connection-delete = Smazat připojení { $name }?
connection-exists = Připojení s tímto názvem už ve složce je.
connection-changed = Připojení mezitím někdo změnil nebo smazal, proto se nic neuložilo.
connection-name = Název:
connection-folder = Složka (Práce/Servery):
no-connections = Žádná připojení.
protocol = Protokol:
host = Server:
host-missing = Zadejte server.
port = Port (prázdné: výchozí):
invalid-port = Port musí být číslo do 65535.
user = Uživatel:
no-password = Neukládat hesla
unchanged-if-empty = prázdné: beze změny
key-file = Soubor se soukromým klíčem:
passphrase = Heslo ke klíči
passphrase-of = Heslo ke klíči { $file }
use-agent = Použít agenta SSH
remote-dir = Vzdálený adresář:
local-dir = Místní adresář:
ftp-passive = FTP: pasivní režim
ftp-ascii = FTP: textový režim (ASCII)
dav-path = Cesta na serveru (Nextcloud: remote.php/dav/files/UŽIVATEL):
s3-bucket = Bucket (prázdné: všechny):
s3-region = Region (prázdné: podle serveru):
s3-bucket-in-host = Bucket je součástí názvu serveru (bucket.server)
s3-keys = Uživatel je ID přístupového klíče, heslo je tajný klíč. Bez nich lze jen číst veřejné buckety.
jump-host = SSH přes server (uživatel@server:port):
jump-key = Klíč pro tento server:
connect-failed = Připojení se nezdařilo
connected = Připojeno k { $name }. Server je v nabídce disků.
not-for-shell = Tento název nejde na příkazovém řádku bezpečně použít.
not-connected = Tento panel není připojen k serveru.
login = Přihlášení
login-refused = Server přihlášení odmítl. Zkuste to znovu.
trust = Důvěřovat
trust-title = Neznámý server
trust-key = Klíč serveru { $host } zatím není známý. Než mu začnete důvěřovat, porovnejte otisk.
trust-certificate = Certifikát serveru { $host } se nepodařilo ověřit. Než mu začnete důvěřovat, porovnejte otisk.
master-password = Hlavní heslo:
password-again = Heslo znovu:
passwords-differ = Hesla jsou prázdná nebo se liší.
change-password = Hlavní heslo…
vault-create = Ochrana připojení
vault-create-help = Připojení a hesla se ukládají šifrovaně. Zvolte hlavní heslo; nelze ho obnovit.
vault-unlock = Odemknout připojení
vault-keychain = Zapamatovat v systémové klíčence
vault-lock = Zamknout
vault-locked = Připojení jsou zamčená.
vault-changed = Trezor mezitím změnil jiný spuštěný program. Zamkněte ho, znovu odemkněte a změnu zopakujte.
quick-view-large = Soubor na serveru je pro rychlý náhled příliš velký. Otevřete ho klávesou F3.
vault-wrong-password = Nesprávné heslo nebo poškozený soubor.
export = Exportovat
export-what = Exportovat:
export-all = Všechna připojení
export-folder = Složku { $name }
export-mode = Hesla:
export-encrypted = Zahrnout, soubor zašifrovat
export-plain = Vynechat, prostý text
export-password = Heslo k souboru:
exported = { $count ->
    [one] { $count } připojení exportováno.
    [few] { $count } připojení exportována.
   *[other] { $count } připojení exportováno.
}
file-exists = Soubor už existuje.
import-help = Total Commander (wcx_ftp.ini, wincmd.ini), WinSCP (WinSCP.ini nebo export .reg) nebo soubor exportovaný odsud (.ucvault, .json).
import-password = Heslo šifrovaného souboru .ucvault, nebo hlavní heslo Total Commanderu či WinSCP:
import-wrong-master = Tohle není hlavní heslo k tomuto souboru. Když pole necháte prázdné, připojení se naimportují bez hesel.
import-nothing = Soubor neobsahuje žádná připojení.
import-preview = Co se naimportuje
import-found = Připojení: { $connections }, oblíbené adresáře: { $dirs }
import-duplicates = Když název existuje:
import-done = Přidáno nebo nahrazeno: { $added }, přeskočeno: { $skipped }

# Lister
view-text = Text
view-image = Obrázek
view-encoding = Kódování
view-wrap = Zalomit
find = Hledat
find-next = Hledat další
find-text = Text:
find-hex = Šestnáctkové bajty (0D 0A)
selection-too-large = Výběr je pro schránku příliš velký.

# Search
search-general = Obecné
search-advanced = Pokročilé
search-name = Hledat:
search-in = Hledat v:
search-depth = Podadresáře:
search-archives = Hledat v archivech
search-marked = Jen v označených adresářích
search-text = Najít text:
whole-words = Celá slova
search-negate = Neobsahuje ho
search-size = Velikost:
search-nowhere = Není zadán adresář k prohledání.
search-among = Jen v nalezených souborech ({ $count })
search-everywhere = Hledat zase všude
search-in-found = Hledat v nalezených
search-new = Nové hledání
search-attributes = Atributy (– nezáleží na nich):
search-help = Názvy: více masek oddělte mezerou nebo středníkem, * zastupuje cokoli, ? jeden znak. Za znakem | následují masky, které se vynechají, například *.rs *.toml | target\.
    Místa: více adresářů oddělte středníkem.
    Text: regulární výraz se hledá po řádcích, v šestnáctkovém zápisu zadejte dvojice číslic, například 50 4B 03 04.
    U atributů znamená pomlčka, že na nich nezáleží, prázdné pole, že je soubor nesmí mít.
    Šipkami nahoru a dolů procházíte dříve zadané hodnoty.
encoding-missing = Vyberte alespoň jedno kódování.
choose-directory = Vybrat adresář
choose-file = Vybrat soubor
drives = Disky
all-drives = Všechny disky
depth-all = Všechny úrovně
depth-none = Jen tento adresář
depth-levels = { $count ->
    [one] { $count } úroveň
    [few] { $count } úrovně
   *[other] { $count } úrovní
}
text-hex = Šestnáctkově
date-older = Starší než:
date-format = RRRR-MM-DD HH:MM
earlier-values = Dřívější hodnoty
close = Zavřít
copy-path = Kopírovat název s cestou
copy-all-paths = Kopírovat všechny nalezené
date-between = Datum mezi:
date-newer = Ne starší než:
minutes = minut
hours = hodin
days = dní
weeks = týdnů
months = měsíců
years = let
attr-directory = Adresář
attr-symlink = Odkaz
attr-hidden = Skrytý
attr-readonly = Jen pro čtení
attr-executable = Spustitelný
duplicates = Hledat duplikáty:
same-name = Stejný název
same-size = Stejná velikost
same-content = Stejný obsah
search-start = Spustit hledání
search-status = Nalezeno: { $found }   souborů: { $files }   adresářů: { $dirs }   nečitelných: { $errors }
search-finished = Hledání skončilo, nalezeno: { $count }. Klepnutím zobrazíte výsledky.
search-stopped = Hledání neskončilo, zatím nalezeno: { $count }. Klepnutím zobrazíte výsledky.
go-to-file = Přejít na soubor
feed-to-listbox = Do panelu

# Multi-rename
cannot-rename-here = Zde nelze soubory přejmenovat.
rename-name-mask = Maska názvu
rename-ext-mask = Přípona
rename-search = Hledat:
rename-replace = Nahradit za:
rename-first-only = Jen první výskyt
rename-in-ext = I v příponě
rename-counter = Čítač
rename-step = krok
rename-digits = číslic
invalid-counter = Čítač vyžaduje celá čísla.
case-unchanged = Velikost beze změny
case-lower = malá písmena
case-upper = VELKÁ PÍSMENA
case-first = První písmeno
case-words = Každé Slovo
rename-start = Přejmenovat
rename-status = K přejmenování: { $changes }, problémů: { $errors }
rename-unchanged = beze změny
rename-duplicate = dvakrát stejný název
rename-exists = už existuje
rename-invalid = nepovolený název
nothing-to-rename = Není co přejmenovat.
nothing-to-undo = Není co vzít zpět.
renamed-all = Všechny soubory byly přejmenovány.
rename-undone = Poslední přejmenování bylo vzato zpět.
rename-rolled-back = Nic nebylo přejmenováno.
rename-stuck = Tyto názvy se nepodařilo vrátit:
edit-names = Upravit názvy…
edit-names-help = Názvy jsou otevřené v textovém editoru, každý na svém řádku. Upravte je, uložte soubor a pak ho načtěte.
edit-names-load = Načíst
edit-names-count = Soubor musí mít { $wanted } řádků, ale má jich { $found }.

# Compare
compare-choose = Vyberte dva soubory, nebo v každém panelu jeden.
files-equal = Soubory jsou shodné.
differences = { $count ->
    [one] { $count } rozdíl
    [few] { $count } rozdíly
   *[other] { $count } rozdílů
}
different-bytes = { $count ->
    [one] { $count } odlišný bajt
    [few] { $count } odlišné bajty
   *[other] { $count } odlišných bajtů
}
next-difference = Další rozdíl
previous-difference = Předchozí rozdíl
ignore-blanks = Ignorovat mezery
compare-binary = Binárně

# Synchronize
sync-subdirs = Podadresáře
sync-by-content = Podle obsahu
sync-ignore-time = Ignorovat datum
sync-asymmetric = Asymetricky (vpravo bude kopie levé strany)
sync-compare = Porovnat
sync-start = Synchronizovat
sync-nothing = Není co synchronizovat.
sync-confirm = Ke zkopírování: { $copy }, ke smazání: { $delete }
sync-empty-side = Pozor: { $path } je prázdný, takže se smažou soubory na druhé straně.
sync-trash = Mazané soubory přesunout do koše, pokud tam je
sync-status = → { $right }   ← { $left }   ✗ { $delete }   ≠ { $undecided }   = { $equal }   jen na jedné straně: { $single }   zobrazeno: { $shown } z { $all }
sync-to-right = Kopírovat doprava →
sync-to-left = ← Kopírovat doleva
sync-delete-left = Smazat vlevo
sync-delete-right = Smazat vpravo
sync-ignore = Nechat být
sync-suggested = Zpět na návrh
sync-for-all = Všechny zobrazené: { $action }
sync-only-marked = Jen označené v panelech
sync-show = Zobrazit:
sync-pairs = na obou stranách
sync-singles = jen na jedné
sync-show-right = Soubory, které půjdou zleva doprava
sync-show-left = Soubory, které půjdou zprava doleva
sync-show-equal = Shodné soubory
sync-show-different = Rozdílné soubory, o kterých je třeba rozhodnout
sync-show-pairs = Soubory, které jsou na obou stranách
sync-show-singles = Soubory, které jsou jen na jedné straně

# Settings
language = Jazyk:
system-language = Podle systému
theme = Motiv:
theme-light = Světlý
theme-dark = Tmavý
file-icons = Ikony souborů:
icons-system = Systémové
icons-simple = Jednoduché
icons-none = Žádné
key-profile = Klávesové zkratky:
profile-native = Nativní
strict-ctrl = Ctrl ponechat jako Ctrl (jinak Cmd)
mac-function-keys = Pro F1–F12 bez Fn zapněte v Nastavení systému › Klávesnice volbu „Používat klávesy F1, F2 atd. jako standardní funkční klávesy“.
editor = Editor (prázdné: podle systému):
terminal-program = Terminál (prázdné: podle systému):
confirm-delete = Potvrzovat mazání
use-clone = Klonovat soubory, kde to disk umožňuje
direct-io-from = Obcházet mezipaměť systému od (MB, 0: nikdy):
buffer-size = Vyrovnávací paměť kopírování (KB):
vault-lock-minutes = Zamknout připojení po (min, 0: nikdy):
config-file = Soubor nastavení: { $path }
press-key = Stiskněte novou zkratku, Esc zruší
shortcut-taken = { $keys } už nespouští „{ $command }“.
shortcut-conflict = { $keys } je přiřazena dvakrát: použije se „{ $kept }“, ne „{ $ignored }“.
page-look = Vzhled
page-files = Zobrazení souborů
page-control = Ovládání
page-operations = Operace
page-history = Záložky a historie
page-connections = Připojení
theme-system = Podle systému
list-font = Písmo seznamů souborů
font = Písmo:
font-default = Výchozí
font-size = Velikost:
shown-bars = Zobrazit v hlavním okně
bar-tools = Lišta ikon
bar-volumes = Disky
bar-tabs = Záložky
bar-line = Příkazový řádek
bar-keys = Funkční klávesy
size-format = Velikosti:
sizes-bytes = Bajty
sizes-kilobytes = Kilobajty
sizes-auto = Automaticky
type-colors = Barvy podle názvu
type-colors-help = Jen pro soubory. Použije se první maska, která vyhoví.
mark-with = Označování myší:
mark-profile = Podle klávesových zkratek
mark-right = Pravým tlačítkem
mark-left = Levým tlačítkem
shortcuts = Zkratky
shortcuts-at-once = Změny zkratek platí hned.
advanced = Pro pokročilé
startup = Po spuštění otevřít:
startup-last = Poslední záložky
startup-fixed = Zvolené adresáře
startup-left = Vlevo:
startup-right = Vpravo:
startup-empty = Prázdné: domovský adresář.
history = Historie
history-directories = Navštívené adresáře:
history-fields = Hodnoty každého pole v dialozích:
history-none = 0: nic se nepamatuje.
clear-history = Vymazat historii
history-cleared = Hotovo. Uložené masky zůstaly.
net-timeout = Časový limit (sekundy):
net-retries = Pokusy po výpadku spojení:
net-passive = FTP: pasivní režim pro nová připojení
net-new-only = Časový limit platí pro servery připojené od této chvíle.
version-new = Je k dispozici verze { $version } (máte { $installed }).
version-newest = Máte nejnovější verzi ({ $version }).
version-news = Co je nového
version-page = Otevřít stránku ke stažení
version-weekly = Jednou týdně zkontrolovat novou verzi (dotaz jde na GitHub)
number-between = { $name }: zadejte číslo od { $from } do { $to }.
show-dates = Datum:
apply = Použít
add = Přidat
remove = Odebrat

# Commands
cmd-switch-panel = Přepnout panel
cmd-cursor-up = Kurzor nahoru
cmd-cursor-down = Kurzor dolů
cmd-page-up = Stránka nahoru
cmd-page-down = Stránka dolů
cmd-cursor-home = První soubor
cmd-cursor-end = Poslední soubor
cmd-select-up = Označit a nahoru
cmd-select-down = Označit a dolů
cmd-open = Otevřít
cmd-go-up = Nadřazený adresář
cmd-go-root = Kořenový adresář
cmd-toggle-select = Označit soubor
cmd-toggle-select-size = Označit soubor, spočítat velikost adresáře
cmd-select-mask = Označit podle masky…
cmd-unselect-mask = Odznačit podle masky…
cmd-invert-selection = Obrátit označení
cmd-select-all = Označit vše
cmd-unselect-all = Odznačit vše
cmd-select-same-ext = Označit stejnou příponu
cmd-view = Zobrazit
cmd-edit = Upravit
cmd-copy = Kopírovat
cmd-move = Přesunout
cmd-rename-inline = Přejmenovat
cmd-make-dir = Nový adresář
cmd-delete = Smazat
cmd-delete-permanent = Trvale smazat
cmd-volumes-left = Seznam disků vlevo
cmd-volumes-right = Seznam disků vpravo
cmd-refresh = Obnovit
cmd-swap-panels = Prohodit panely
cmd-same-path = Stejný adresář ve druhém panelu
cmd-open-in-left = Otevřít v levém panelu
cmd-open-in-right = Otevřít v pravém panelu
cmd-history-back = Zpět
cmd-history-forward = Vpřed
cmd-hotlist = Oblíbené adresáře
cmd-new-tab = Nová záložka
cmd-close-tab = Zavřít záložku
cmd-next-tab = Další záložka
cmd-prev-tab = Předchozí záložka
cmd-quick-filter = Rychlý filtr
cmd-toggle-hidden = Zobrazit skryté soubory
cmd-sort-name = Řadit podle názvu
cmd-sort-ext = Řadit podle přípony
cmd-sort-size = Řadit podle velikosti
cmd-sort-date = Řadit podle data
cmd-sort-none = Neřadit
cmd-sort-reverse = Obrácené pořadí
cmd-view-brief = Stručné zobrazení
cmd-view-full = Podrobné zobrazení
cmd-dir-history = Navštívené adresáře
cmd-main-menu = Hlavní menu
cmd-about = O programu
cmd-dir-sizes = Spočítat velikosti adresářů
cmd-branch-view = Zobrazit včetně podadresářů
cmd-quick-view = Rychlý náhled
cmd-search = Hledat…
cmd-multi-rename = Hromadné přejmenování…
cmd-sync-dirs = Synchronizovat adresáře…
cmd-compare-content = Porovnat soubory…
cmd-checksum = Vytvořit kontrolní součty…
cmd-verify-checksum = Ověřit kontrolní součty
cmd-pack = Sbalit…
cmd-unpack = Rozbalit…
cmd-permissions = Práva a vlastník…
cmd-attributes = Atributy…
cmd-properties = Vlastnosti…
cmd-package-contents = Zobrazit obsah balíčku
cmd-map-drive = Připojit síťový disk…
cmd-transfers = Přenosy na pozadí
cmd-connections = Připojení…
cmd-disconnect = Odpojit
cmd-import = Importovat připojení…
cmd-command-line = Příkazový řádek
cmd-insert-name = Název souboru do příkazového řádku
cmd-insert-path = Cestu do příkazového řádku
cmd-edit-path = Upravit cestu
cmd-copy-names = Kopírovat názvy do schránky
cmd-terminal = Terminál zde
cmd-settings = Nastavení…
cmd-toggle-theme = Světlý nebo tmavý motiv
cmd-manual = Uživatelská příručka
cmd-help = Klávesové zkratky
cmd-check-updates = Zkontrolovat novou verzi
cmd-quit = Ukončit
mac-services = Služby
mac-hide = Skrýt Ultimate Commander
mac-hide-others = Skrýt ostatní
mac-show-all = Zobrazit vše

options = Volby
append = Připojit na konec
overwrite-smaller = Přepsat všechny menší
overwrite-larger = Přepsat všechny větší
policy-smaller = Přepsat menší
policy-larger = Přepsat větší
conflict-target = Cíl
conflict-source = Zdroj
conflict-newer = novější
conflict-larger = větší
only-files = Jen soubory tohoto typu:
only-files-not-here = Soubory vkládané do archivu nelze omezit na jeden typ.
pack-each = Každý soubor nebo adresář do vlastního archivu
totals = { $files }, { $dirs }, { $size }
totals-on-disk = Na disku: { $size }
totals-counting = počítám…
directories = { $count ->
    [one] { $count } adresář
    [few] { $count } adresáře
   *[other] { $count } adresářů
}
totals-unreadable = { $count ->
    [one] { $count } adresář nelze přečíst.
    [few] { $count } adresáře nelze přečíst.
   *[other] { $count } adresářů nelze přečíst.
}
only-differences = Jen rozdíly
swap-sides = Prohodit strany
mask-help = Maska, např. *.rs; *.toml | target\ :
mask-keep = Uložit masku
mask-kept = Maska zůstane nahoře v seznamu.
mask-removed = Maska už není mezi uloženými.
lister-file = Soubor
lister-edit = Úpravy
lister-view = Zobrazení
lister-next = Další soubor
lister-previous = Předchozí soubor
go-to-place = Přejít na…
go-to-place-help = Místo v souboru v procentech, nebo pořadí bajtu (i 0x…):
rename-search-replace = Hledat a nahradit
rename-case = Velikost písmen
rename-start-at = od
rename-old = Původní název
rename-new = Nový název
rename-note = Poznámka
preset-save = Uložit jako předvolbu…
preset-name = Název předvolby:
preset-delete = Smazat předvolbu „{ $name }“
place-name = Původní název
place-name-part = 1. až 3. znak původního názvu
place-ext = Původní přípona
place-counter = Čítač
place-parent = Název adresáře
place-date = Datum souboru: rok, měsíc, den
place-time = Čas souboru: hodiny, minuty
copy = Kopírovat
select-all = Vybrat vše
cmd-compare-dirs = Porovnat adresáře (označit rozdíly)
cmd-save-selection = Zapamatovat označení
cmd-restore-selection = Obnovit označení
cmd-only-marked = Jen označené soubory
cmd-copy-paths = Kopírovat názvy s cestou
cmd-test-archive = Otestovat archivy
cmd-occupied-space = Obsazené místo…
cmd-dir-tree = Strom adresářů…
cmd-split-file = Rozdělit soubor…
cmd-combine-files = Spojit soubory…
tree-help = Psaním hledáte adresář, šipkami větve otevíráte a zavíráte.
dirs-equal = Na obou stranách jsou stejné soubory.
test-choose = Vyberte archivy, které se mají otestovat.
job-test = Test: { $what }
test-ok = Bez chyb: { $what }
test-bad = Nalezené chyby: { $count }
split-choose = Nastavte kurzor na soubor, který se má rozdělit.
split-to = Rozdělit { $what } do adresáře:
split-size = Velikost jedné části (B, KB, MB, GB):
job-split = Rozdělení: { $what }
combine-choose = Nastavte kurzor na první část (název.001).
combine-to = Spojit části ({ $count }) do souboru:
job-combine = Spojení: { $what }
dirs-differ = { $count ->
    [one] Označen { $count } soubor.
    [few] Označeny { $count } soubory.
   *[other] Označeno { $count } souborů.
}

# Errors: what is said before the message of the system or the server
error-not-found = nenalezeno
error-permission = přístup odepřen
error-exists = už existuje
error-no-space = není dost místa
error-not-dir = není to adresář
error-is-dir = je to adresář
error-not-empty = adresář není prázdný
error-name = nepovolený název
error-unsupported = zde to nejde
error-cancelled = zrušeno
error-login = přihlášení se nezdařilo
error-connection = spojení se přerušilo
error-disk-gone = disk už není připojený
error-replaced = pod tímto názvem je mezitím jiný soubor; chcete-li pokračovat s ním, zkuste to znovu
error-other-disk = v tomto adresáři je připojený jiný disk; chcete-li smazat i jeho obsah, zkuste to znovu
error-no-target = tento adresář neexistuje, možná chybí disk; chcete-li ho vytvořit, zkuste to znovu
error-archive-changed = archiv mezitím změnil jiný program, proto zůstal, jak je
error-archive-stale = archiv se od otevření změnil; obnovte panel

# Warnings of file operations
warn-changed = { $path }: od porovnání se změnil, zůstal beze změny
warn-skipped = přeskočeno: { $error }
warn-name = { $path }: název, který nejde použít ve Windows: { $why }
warn-time = datum a čas se nezachovaly: { $error }
warn-permissions = oprávnění se nezachovala: { $error }
warn-kept = { $path }: po zkopírování se změnil, zůstal zachován
warn-exists = přeskočeno, cíl existuje: { $path }
warn-same-name = { $path }: soubor tohoto názvu sem byl právě uložen, tento proto dostal číslo
warn-source = { $path }: zdroj se během kopírování změnil
warn-special = přeskočen speciální soubor: { $path }
warn-originals-missed = některé soubory se nezabalily, proto originály zůstaly
warn-originals-changed = soubory se během balení změnily, proto originály zůstaly
warn-original-changed = { $path }: během balení se změnil, proto originál zůstal
warn-connection = spojení se přerušilo, další pokus: { $error }

# Warnings of the import
import-w-settings = { $name }: nastavení nenalezeno
import-w-password = { $name }: heslo nelze přečíst
import-w-damaged = { $name }: heslo je poškozené nebo chráněné jiným hlavním heslem
import-w-protected = Hesla chráněná hlavním heslem programu { $program }: { $count }. Chcete-li je importovat, vraťte se a zadejte ho.
import-w-host = { $name }: chybí název serveru, přeskočeno
import-w-protocol = { $name }: tento protokol není podporován, přeskočeno
import-w-key-path = { $name }: klíč SSH { $key } má cestu z Windows, vyberte soubor s klíčem znovu
import-w-ppk = { $name }: klíče PuTTY (.ppk) je třeba převést do formátu OpenSSH
import-w-tunnel-empty = { $name }: tunel SSH nemá server, doplňte ho nebo tunel odeberte
import-w-tunnel = { $name }: tunel SSH funguje jen pro SFTP a SCP, připojení bude odmítnuto
import-w-list = Seznam adresářů je v jiném souboru: { $file }
import-w-not-dir = { $name }: není to adresář, přeskočeno
import-w-windows-path = { $name }: { $path } je cesta z Windows
