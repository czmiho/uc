# Teksty polskie.
# General
ok = OK
cancel = Anuluj
save = Zapisz
delete = Usuń
rename = Zmień nazwę
skip = Pomiń
skip-all = Pomiń wszystkie
retry = Ponów
stop = Zatrzymaj
undo = Cofnij
next = Dalej
change = Zmień
reset = Przywróć
file = Plik
filter = Filtr
mask = Maska
regex = Wyrażenie regularne
warnings = Ostrzeżenia:
presets = Szablony
preset-name-missing = Podaj nazwę szablonu.
loading = Wczytywanie…
invalid-value = Ta wartość jest nieprawidłowa.
not-found = Nic nie znaleziono.
case-sensitive = Rozróżniaj wielkość liter
ignore-case = Ignoruj wielkość liter
follow-links = Podążaj za dowiązaniami symbolicznymi
files = { $count ->
    [one] { $count } plik
    [few] { $count } pliki
   *[many] { $count } plików
}
and-more = … i jeszcze { $count }
invalid-date = „{ $text }” nie jest datą. Użyj RRRR-MM-DD lub RRRR-MM-DD GG:MM.
no-terminal-here = W tym miejscu nie można otworzyć terminala.
no-commands-here = Polecenia działają tylko w katalogach tego komputera, a ten panel pokazuje inne miejsce. Polecenie zostało zachowane.
config-broken = Nie udało się odczytać ustawień, użyto domyślnych. Plik pozostanie bez zmian, dopóki nie zapiszesz ustawień.
    { $error }

# Main menu
menu-files = &Pliki
menu-mark = &Zaznacz
menu-commands = Po&lecenia
menu-net = &Sieć
menu-show = &Widok
menu-options = &Konfiguracja
menu-help = Pomo&c

# Panels
column-name = Nazwa
column-ext = Rozsz.
column-size = Rozmiar
column-date = Data
column-attr = Atrybuty
dir-mark = <DIR>
branch-mark = [z podkatalogami]
free-of = wolne { $free } z { $total }
volume-eject = Wysuń
volume-disconnect = Odłącz
ejected = { $name } można teraz odłączyć.
eject-failed = Nie można odłączyć { $name }
disk-gone = { $path }: dysk nie jest już podłączony.
status-line = { $bytes } / { $all } w { $files } / { $allfiles } plikach, { $dirs } / { $alldirs } katalogów
quick-search = Szukaj: { $text }
history-empty = Nie ma jeszcze innych katalogów
about-text = Ultimate Commander { $version }
    Dwupanelowy menedżer plików dla systemów Linux, macOS i Windows.
    Licencja: GNU GPL, wersja 2 lub nowsza. Ikony: Lucide (ISC).
hotlist-add = Dodaj bieżący katalog…
hotlist-remove = Usuń bieżący katalog
hotlist-name = Nazwa na liście ulubionych
tab-lock = Zablokuj kartę
tab-close-others = Zamknij pozostałe karty
jobs-running = { $count ->
    [one] { $count } operacja w toku
    [few] { $count } operacje w toku
   *[many] { $count } operacji w toku
}
mask-dirs = Także katalogi
quit-title = Zakończ
quit-edited = Te pliki zmieniono tutaj, ale nie zapisano ich z powrotem:
quit-running = { $count ->
    [one] { $count } operacja na plikach nadal trwa.
    [few] { $count } operacje na plikach nadal trwają.
   *[many] { $count } operacji na plikach nadal trwa.
}
quit-cancel-jobs = Anuluj je i zakończ

# File operations
queue = Do kolejki
background = W tle
on-conflict = Jeśli cel istnieje:
overwrite = Zastąp
overwrite-all = Zastąp wszystkie
overwrite-older = Zastąp wszystkie starsze
rename-all = Zmień nazwy wszystkich
policy-ask = Pytaj
policy-older = Zastąp starsze
policy-rename = Zmień nazwę
copy-to = Kopiuj { $what } do:
move-to = Przenieś { $what } do:
verify-copy = Sprawdź skopiowane pliki
copy-security = Kopiuj uprawnienia NTFS
copy-access = Kopiuj listy dostępu (ACL)
keep-structure = Zachowaj strukturę katalogów
no-trash-here = Ten dysk nie ma kosza.
delete-to-trash = Przenieść { $what } do kosza?
delete-forever = Trwale usunąć { $what }? Tego nie można cofnąć.
make-dir-help = Nowy katalog; a/b tworzy zagnieżdżone, a|b kilka:
conflict-exists = Cel już istnieje:
conflict-changed = Od czasu otwarcia pliku ktoś go tam zmienił:
conflict-new-name = Nowa nazwa:
archive-read-only = Zmieniać można tylko archiwa ZIP.
pack-to = Spakuj { $what } do:
pack-kind = Format:
pack-level = Kompresja:
level-store = Brak
level-fast = Szybka
level-normal = Normalna
level-best = Najlepsza
pack-password = Hasło (ZIP i 7z, opcjonalnie):
pack-no-password = Hasło mogą mieć tylko archiwa ZIP i 7z.
pack-overwrite = Zastąp istniejące archiwum
pack-move = Przenieś do archiwum (usuń spakowane pliki)
unpack-to = Rozpakuj { $what } do:
unpack-own-dir = Każde archiwum do osobnego katalogu
unpack-password = Hasło, jeśli archiwum je ma:
archive-password = Hasło archiwum
archive-encrypted = Archiwum { $name } jest chronione hasłem.
wrong-password = Błędne hasło do { $name }.
password = Hasło
checksum-kind = Algorytm:
checksum-to = Sumy kontrolne, { $what } (rozszerzenie zostanie dodane):
not-a-checksum-file = Wybierz plik z sumami kontrolnymi (.md5, .sha256, …).
sums-ok = { $count ->
    [one] Sprawdzono { $count } plik, wszystko w porządku.
    [few] Sprawdzono { $count } pliki, wszystko w porządku.
   *[many] Sprawdzono { $count } plików, wszystko w porządku.
}
sums-bad = Błędne pliki, { $bad } z { $count }:
sum-mismatch = { $name }: inna zawartość
sum-unreadable = { $name }: { $error }
no-permissions-here = Tutaj nie można zmieniać uprawnień.
permissions-octal = Uprawnienia (ósemkowo):
values-differ = (różne)
file-owner = Właściciel
file-group = Grupa
file-others = Inni
may-read = Odczyt
may-write = Zapis
may-execute = Wykonanie
special-bits = Specjalne
invalid-octal = Podaj trzy lub cztery cyfry od 0 do 7.
owner-needs-root = Tylko administrator może ustawić właściciela lub obcą grupę.
set-modified = Zmień datę i godzinę:
time-now = Teraz
apply-to-all = Pliki i katalogi
apply-to-files = Tylko pliki
apply-to-dirs = Tylko katalogi
apply-exact = Ustaw wszystkie pokazane wartości, nie tylko zmienione
as-administrator = Wykonaj jako administrator (zapyta o hasło)
nothing-changes = Nic się nie zmieni.
nothing-chosen = Nie ma pliku do przetworzenia. Zaznacz pliki lub ustaw kursor na jednym z nich.
same-directories = Oba panele pokazują ten sam katalog.
will-change = Zmieni się: { $what }
dos-readonly = Tylko do odczytu
dos-hidden = Ukryty
file-locked = Zablokowany
dos-system = Systemowy
dos-archive = Archiwalny
dos-compressed = Skompresowany
access-full = Pełna kontrola
access-modify = Modyfikacja
access-read-execute = Odczyt i wykonywanie
access-read = Odczyt
access-write = Zapis
access-special = Specjalne
access-denied = Odmowa: { $what }
access-inherited = dziedziczone
access-reset = Tylko uprawnienia z katalogu nadrzędnego
access-edit = Edytuj uprawnienia…
permissions-deep = Wraz z podkatalogami
upload = Wyślij
edit-read-only = Nie można zapisywać plików bezpośrednio w archiwum. Zmieniony plik pozostaje tutaj: { $copy }
upload-changed-title = Plik został zmieniony
upload-changed = Zapisać zmieniony plik z powrotem do { $path }?

# Jobs
job-copy = Kopiowanie: { $what }
job-move = Przenoszenie: { $what }
job-delete = Usuwanie: { $what }
job-pack = Pakowanie: { $what }
job-unpack = Rozpakowywanie: { $what }
job-checksum = Sumy kontrolne: { $what }
job-verify = Sprawdzanie: { $what }
job-permissions = Uprawnienia: { $what }
job-fetch = Pobieranie: { $name }
job-upload = Wysyłanie: { $name }
job-search = Szukanie: { $what }
job-compare = Porównywanie { $left } i { $right }
job-sync = Synchronizacja { $left } i { $right }
job-waiting = { $title }: czeka na odpowiedź. Kliknij, aby zdecydować.
job-warnings = { $title }: ostrzeżenia
job-done = { $title }: gotowe
job-done-warnings = { $title }: gotowe, ostrzeżenia: { $count }
progress-files = { $done } / { $total } plików, { $bytes } / { $all }
progress-left = pozostało { $time }
pause = Wstrzymaj
resume = Wznów
state-paused = Wstrzymano
state-queued = W kolejce
state-running = W toku
state-waiting = Czeka na odpowiedź
state-done = Gotowe
state-failed = Niepowodzenie: { $error }
state-cancelled = Anulowano
speed-limit = Limit szybkości
speed-limit-help = Bajty na sekundę, np. 500K lub 10M; puste oznacza brak limitu:
clear-finished = Usuń zakończone
no-jobs = Brak operacji na plikach.
decide = Zdecyduj…
move-up = Przesuń w górę
move-down = Przesuń w dół
start-now = Uruchom teraz

# Servers
connect = Połącz
connection = Połączenie
connection-new = Nowe…
connection-edit = Edytuj…
connection-copy = Duplikuj…
connection-delete = Usunąć połączenie { $name }?
connection-exists = Połączenie o tej nazwie już istnieje w tym folderze.
connection-changed = Połączenie zostało w międzyczasie zmienione lub usunięte, więc nic nie zapisano.
connection-name = Nazwa:
connection-folder = Folder (Praca/Serwery):
no-connections = Brak połączeń.
protocol = Protokół:
host = Serwer:
host-missing = Podaj serwer.
port = Port (puste: domyślny):
invalid-port = Port musi być liczbą do 65535.
user = Użytkownik:
no-password = Nie zapisuj haseł
unchanged-if-empty = puste: bez zmian
key-file = Plik klucza prywatnego:
passphrase = Hasło klucza
passphrase-of = Hasło klucza { $file }
use-agent = Użyj agenta SSH
remote-dir = Katalog zdalny:
local-dir = Katalog lokalny:
ftp-passive = FTP: tryb pasywny
ftp-ascii = FTP: tryb tekstowy (ASCII)
dav-path = Ścieżka na serwerze (Nextcloud: remote.php/dav/files/UŻYTKOWNIK):
s3-bucket = Zasobnik (puste: wszystkie):
s3-region = Region (puste: według serwera):
s3-bucket-in-host = Zasobnik jest częścią nazwy serwera (zasobnik.serwer)
s3-keys = Użytkownik to identyfikator klucza dostępu, hasło to klucz tajny. Bez nich można czytać tylko publiczne zasobniki.
jump-host = Serwer pośredni SSH (użytkownik@serwer:port):
jump-key = Plik klucza dla serwera pośredniego:
connect-failed = Połączenie nie powiodło się
connected = Połączono z { $name }. Serwer jest na liście dysków.
not-for-shell = Tej nazwy nie można bezpiecznie użyć w wierszu poleceń.
not-connected = Ten panel nie jest połączony z serwerem.
login = Logowanie
login-refused = Serwer odrzucił logowanie. Spróbuj ponownie.
trust = Ufaj
trust-title = Nieznany serwer
trust-key = Klucz serwera { $host } nie jest jeszcze znany. Zanim mu zaufasz, porównaj odcisk.
trust-certificate = Nie udało się zweryfikować certyfikatu serwera { $host }. Zanim mu zaufasz, porównaj odcisk.
master-password = Hasło główne:
password-again = Powtórz hasło:
passwords-differ = Hasła są puste lub różne.
change-password = Hasło główne…
vault-create = Ochrona połączeń
vault-create-help = Połączenia i hasła są przechowywane w postaci zaszyfrowanej. Wybierz hasło główne; nie można go odzyskać.
vault-unlock = Odblokuj połączenia
vault-keychain = Zapamiętaj w systemowym pęku kluczy
vault-lock = Zablokuj
vault-locked = Połączenia są zablokowane.
vault-changed = Inny uruchomiony program zmienił sejf. Zablokuj go, ponownie odblokuj i powtórz zmianę.
quick-view-large = Plik na serwerze jest za duży do szybkiego podglądu. Otwórz go klawiszem F3.
vault-wrong-password = Błędne hasło lub uszkodzony plik.
export = Eksportuj
export-what = Eksportuj:
export-all = Wszystkie połączenia
export-folder = Folder { $name }
export-mode = Hasła:
export-encrypted = Dołącz, zaszyfruj plik
export-plain = Pomiń, zwykły tekst
export-password = Hasło do pliku:
exported = { $count ->
    [one] Wyeksportowano { $count } połączenie.
    [few] Wyeksportowano { $count } połączenia.
   *[many] Wyeksportowano { $count } połączeń.
}
file-exists = Plik już istnieje.
import-help = Total Commander (wcx_ftp.ini, wincmd.ini), WinSCP (WinSCP.ini lub eksport .reg) albo plik wyeksportowany stąd (.ucvault, .json).
import-password = Hasło zaszyfrowanego pliku .ucvault albo hasło główne programu Total Commander lub WinSCP:
import-wrong-master = To nie jest hasło główne tego pliku. Zostaw pole puste, aby zaimportować bez haseł.
import-nothing = Plik nie zawiera żadnych połączeń.
import-preview = Co zostanie zaimportowane
import-found = Połączenia: { $connections }, ulubione katalogi: { $dirs }
import-duplicates = Jeśli nazwa istnieje:
import-done = Dodano lub zastąpiono: { $added }, pominięto: { $skipped }

# Lister
view-text = Tekst
view-image = Obraz
view-encoding = Kodowanie
view-wrap = Zawijaj
find = Znajdź
find-next = Znajdź następne
find-text = Tekst:
find-hex = Bajty szesnastkowo (0D 0A)
selection-too-large = Zaznaczenie jest za duże dla schowka.

# Search
search-general = Ogólne
search-advanced = Zaawansowane
search-name = Szukaj:
search-in = Szukaj w:
search-depth = Podkatalogi:
search-archives = Szukaj w archiwach
search-marked = Tylko w zaznaczonych katalogach
search-text = Znajdź tekst:
whole-words = Całe wyrazy
search-negate = Niezawierające go
search-size = Rozmiar:
search-nowhere = Nie podano katalogu do przeszukania.
search-among = Tylko w znalezionych plikach ({ $count })
search-everywhere = Szukaj znowu wszędzie
search-in-found = Szukaj w znalezionych
search-new = Nowe szukanie
search-attributes = Atrybuty (– bez znaczenia):
search-help = Nazwy: kilka masek oddziel spacją lub średnikiem, * zastępuje dowolne znaki, ? jeden znak. Maski po znaku | są pomijane, na przykład *.rs *.toml | target\.
    Miejsca: kilka katalogów oddziel średnikiem.
    Tekst: wyrażenie regularne jest szukane wiersz po wierszu; szesnastkowo podaj pary cyfr, na przykład 50 4B 03 04.
    Przy atrybutach kreska oznacza, że nie mają znaczenia, a puste pole, że plik nie może ich mieć.
    Strzałkami w górę i w dół przeglądasz wcześniejsze wartości.
encoding-missing = Wybierz co najmniej jedno kodowanie.
choose-directory = Wybierz katalog
choose-file = Wybierz plik
drives = Dyski
all-drives = Wszystkie dyski
depth-all = Wszystkie poziomy
depth-none = Tylko ten katalog
depth-levels = { $count ->
    [one] { $count } poziom
    [few] { $count } poziomy
   *[many] { $count } poziomów
}
text-hex = Szesnastkowo
date-older = Starsze niż:
date-format = RRRR-MM-DD GG:MM
earlier-values = Wcześniejsze wartości
close = Zamknij
copy-path = Kopiuj nazwę ze ścieżką
copy-all-paths = Kopiuj wszystkie znalezione
date-between = Data między:
date-newer = Nie starsze niż:
minutes = minut
hours = godzin
days = dni
weeks = tygodni
months = miesięcy
years = lat
attr-directory = Katalog
attr-symlink = Dowiązanie
attr-hidden = Ukryty
attr-readonly = Tylko do odczytu
attr-executable = Wykonywalny
duplicates = Znajdź duplikaty:
same-name = Ta sama nazwa
same-size = Ten sam rozmiar
same-content = Ta sama zawartość
search-start = Rozpocznij szukanie
search-status = Znaleziono: { $found }   plików: { $files }   katalogów: { $dirs }   nieczytelnych: { $errors }
search-finished = Szukanie zakończone, znaleziono: { $count }. Kliknij, aby pokazać wyniki.
search-stopped = Szukanie nie zostało ukończone, dotąd znaleziono: { $count }. Kliknij, aby pokazać wyniki.
go-to-file = Przejdź do pliku
feed-to-listbox = Do panelu

# Multi-rename
cannot-rename-here = Tutaj nie można zmieniać nazw plików.
rename-name-mask = Maska nazwy
rename-ext-mask = Rozszerzenie
rename-search = Szukaj:
rename-replace = Zamień na:
rename-first-only = Tylko pierwsze wystąpienie
rename-in-ext = Także w rozszerzeniu
rename-counter = Licznik
rename-step = krok
rename-digits = cyfr
invalid-counter = Licznik wymaga liczb całkowitych.
case-unchanged = Wielkość liter bez zmian
case-lower = małe litery
case-upper = WIELKIE LITERY
case-first = Pierwsza litera
case-words = Każdy Wyraz
rename-start = Zmień nazwy
rename-status = Do zmiany: { $changes }, problemy: { $errors }
rename-unchanged = bez zmian
rename-duplicate = dwa razy ta sama nazwa
rename-exists = już istnieje
rename-invalid = niedozwolona
nothing-to-rename = Nie ma czego zmieniać.
nothing-to-undo = Nie ma czego cofnąć.
renamed-all = Zmieniono nazwy wszystkich plików.
rename-undone = Cofnięto ostatnią zmianę nazw.
rename-rolled-back = Nie zmieniono żadnej nazwy.
rename-stuck = Tych nazw nie udało się przywrócić:
edit-names = Edytuj nazwy…
edit-names-help = Nazwy są otwarte w edytorze tekstu, po jednej w wierszu. Zmień je, zapisz plik, a potem go wczytaj.
edit-names-load = Wczytaj
edit-names-count = Plik musi mieć tyle wierszy: { $wanted }, a ma: { $found }.

# Compare
compare-choose = Wybierz dwa pliki albo po jednym w każdym panelu.
files-equal = Pliki są identyczne.
differences = { $count ->
    [one] { $count } różnica
    [few] { $count } różnice
   *[many] { $count } różnic
}
different-bytes = { $count ->
    [one] { $count } różny bajt
    [few] { $count } różne bajty
   *[many] { $count } różnych bajtów
}
next-difference = Następna różnica
previous-difference = Poprzednia różnica
ignore-blanks = Ignoruj odstępy
compare-binary = Binarnie

# Synchronize
sync-subdirs = Podkatalogi
sync-by-content = Według zawartości
sync-ignore-time = Ignoruj datę
sync-asymmetric = Asymetrycznie (prawa strona stanie się kopią lewej)
sync-compare = Porównaj
sync-start = Synchronizuj
sync-nothing = Nie ma czego synchronizować.
sync-confirm = Pliki do skopiowania: { $copy }, do usunięcia: { $delete }
sync-empty-side = Uwaga: { $path } jest pusty, więc usunięte zostaną pliki po drugiej stronie.
sync-trash = Przenoś usuwane pliki do kosza, jeśli jest dostępny
sync-status = → { $right }   ← { $left }   ✗ { $delete }   ≠ { $undecided }   = { $equal }   po jednej stronie: { $single }   pokazano: { $shown } z { $all }
sync-to-right = Kopiuj w prawo →
sync-to-left = ← Kopiuj w lewo
sync-delete-left = Usuń po lewej
sync-delete-right = Usuń po prawej
sync-ignore = Zostaw bez zmian
sync-suggested = Wróć do propozycji
sync-for-all = Wszystkie pokazane: { $action }
sync-only-marked = Tylko zaznaczone w panelach
sync-show = Pokaż:
sync-pairs = po obu stronach
sync-singles = po jednej stronie
sync-show-right = Pliki kopiowane z lewej na prawą
sync-show-left = Pliki kopiowane z prawej na lewą
sync-show-equal = Jednakowe pliki
sync-show-different = Różne pliki, które wymagają decyzji
sync-show-pairs = Pliki, które są po obu stronach
sync-show-singles = Pliki, które są tylko po jednej stronie

# Settings
language = Język:
system-language = Jak w systemie
theme = Motyw:
theme-light = Jasny
theme-dark = Ciemny
file-icons = Ikony plików:
icons-system = Systemowe
icons-simple = Proste
icons-none = Brak
key-profile = Skróty:
profile-native = Natywne
strict-ctrl = Zachowaj Ctrl jako Ctrl (inaczej Cmd)
mac-function-keys = Aby używać F1–F12 bez Fn, włącz w Ustawieniach systemowych › Klawiatura opcję „Używaj klawiszy F1, F2 itd. jako standardowych klawiszy funkcyjnych”.
editor = Edytor (puste: domyślny systemu):
terminal-program = Terminal (puste: domyślny systemu):
confirm-delete = Potwierdzaj usuwanie
use-clone = Klonuj pliki tam, gdzie pozwala na to dysk
direct-io-from = Omijaj pamięć podręczną systemu od (MB, 0: nigdy):
buffer-size = Bufor kopiowania (KB):
vault-lock-minutes = Blokuj połączenia po (minuty, 0: nigdy):
config-file = Plik ustawień: { $path }
press-key = Naciśnij nowy skrót, Esc anuluje
shortcut-taken = { $keys } nie uruchamia już „{ $command }”.
shortcut-conflict = { $keys } przypisano dwa razy: działa „{ $kept }”, a „{ $ignored }” nie.
page-look = Wygląd
page-files = Pliki w panelach
page-control = Klawiatura i mysz
page-operations = Operacje
page-history = Karty i historia
page-connections = Połączenia
theme-system = Jak w systemie
list-font = Czcionka list plików
font = Czcionka:
font-default = Domyślna
font-size = Rozmiar:
shown-bars = Pokaż w głównym oknie
bar-tools = Pasek narzędzi
bar-volumes = Dyski
bar-tabs = Karty
bar-line = Wiersz polecenia
bar-keys = Klawisze funkcyjne
size-format = Rozmiary:
sizes-bytes = Bajty
sizes-kilobytes = Kilobajty
sizes-auto = Automatycznie
type-colors = Kolory według nazwy
type-colors-help = Tylko dla plików. Obowiązuje pierwsza pasująca maska.
mark-with = Zaznaczaj pliki:
mark-profile = Tak jak skróty
mark-right = Prawym przyciskiem
mark-left = Lewym przyciskiem
shortcuts = Skróty
shortcuts-at-once = Zmiany skrótów działają od razu.
advanced = Zaawansowane
startup = Po uruchomieniu otwórz:
startup-last = Ostatnie karty
startup-fixed = Te katalogi
startup-left = Po lewej:
startup-right = Po prawej:
startup-empty = Puste: katalog domowy.
history = Historia
history-directories = Odwiedzone katalogi:
history-fields = Wartości każdego pola w oknach dialogowych:
history-none = 0: nic nie jest zapamiętywane.
clear-history = Wyczyść historię
history-cleared = Gotowe. Zachowane maski pozostały.
net-timeout = Limit czasu (sekundy):
net-retries = Próby po utracie połączenia:
net-passive = FTP: tryb pasywny dla nowych połączeń
net-new-only = Limit czasu dotyczy serwerów połączonych od tej chwili.
version-new = Dostępna jest wersja { $version } (masz { $installed }).
version-newest = Masz najnowszą wersję ({ $version }).
version-news = Co nowego
version-page = Otwórz stronę pobierania
version-weekly = Raz w tygodniu sprawdzaj nową wersję (pyta GitHub)
number-between = { $name }: podaj liczbę od { $from } do { $to }.
show-dates = Daty:
apply = Zastosuj
add = Dodaj
remove = Usuń

# Commands
cmd-switch-panel = Przełącz panel
cmd-cursor-up = Kursor w górę
cmd-cursor-down = Kursor w dół
cmd-page-up = Strona w górę
cmd-page-down = Strona w dół
cmd-cursor-home = Pierwszy plik
cmd-cursor-end = Ostatni plik
cmd-select-up = Zaznacz i w górę
cmd-select-down = Zaznacz i w dół
cmd-open = Otwórz
cmd-go-up = Katalog nadrzędny
cmd-go-root = Katalog główny
cmd-toggle-select = Zaznacz plik
cmd-toggle-select-size = Zaznacz plik, oblicz rozmiar katalogu
cmd-select-mask = Zaznacz według maski…
cmd-unselect-mask = Odznacz według maski…
cmd-invert-selection = Odwróć zaznaczenie
cmd-select-all = Zaznacz wszystko
cmd-unselect-all = Odznacz wszystko
cmd-select-same-ext = Zaznacz to samo rozszerzenie
cmd-view = Podgląd
cmd-edit = Edytuj
cmd-copy = Kopiuj
cmd-move = Przenieś
cmd-rename-inline = Zmień nazwę
cmd-make-dir = Nowy katalog
cmd-delete = Usuń
cmd-delete-permanent = Usuń trwale
cmd-volumes-left = Lista dysków po lewej
cmd-volumes-right = Lista dysków po prawej
cmd-refresh = Odśwież
cmd-swap-panels = Zamień panele
cmd-same-path = Ten sam katalog w drugim panelu
cmd-open-in-left = Otwórz w lewym panelu
cmd-open-in-right = Otwórz w prawym panelu
cmd-history-back = Wstecz
cmd-history-forward = Dalej
cmd-hotlist = Ulubione katalogi
cmd-new-tab = Nowa karta
cmd-close-tab = Zamknij kartę
cmd-next-tab = Następna karta
cmd-prev-tab = Poprzednia karta
cmd-quick-filter = Szybki filtr
cmd-toggle-hidden = Pokaż ukryte pliki
cmd-sort-name = Sortuj według nazwy
cmd-sort-ext = Sortuj według rozszerzenia
cmd-sort-size = Sortuj według rozmiaru
cmd-sort-date = Sortuj według daty
cmd-sort-none = Bez sortowania
cmd-sort-reverse = Odwrotna kolejność
cmd-view-brief = Widok skrócony
cmd-view-full = Widok pełny
cmd-dir-history = Odwiedzone katalogi
cmd-main-menu = Menu główne
cmd-about = O programie
cmd-dir-sizes = Oblicz rozmiary katalogów
cmd-branch-view = Widok z podkatalogami
cmd-quick-view = Szybki podgląd
cmd-search = Szukaj…
cmd-multi-rename = Zbiorcza zmiana nazw…
cmd-sync-dirs = Synchronizuj katalogi…
cmd-compare-content = Porównaj pliki…
cmd-checksum = Utwórz sumy kontrolne…
cmd-verify-checksum = Sprawdź sumy kontrolne
cmd-pack = Spakuj…
cmd-unpack = Rozpakuj…
cmd-permissions = Uprawnienia i właściciel…
cmd-attributes = Atrybuty…
cmd-properties = Właściwości…
cmd-package-contents = Pokaż zawartość pakietu
cmd-map-drive = Mapuj dysk sieciowy…
cmd-transfers = Transfery w tle
cmd-connections = Połączenia…
cmd-disconnect = Rozłącz
cmd-import = Importuj połączenia…
cmd-command-line = Wiersz polecenia
cmd-insert-name = Nazwa pliku do wiersza polecenia
cmd-insert-path = Ścieżka do wiersza polecenia
cmd-edit-path = Edytuj ścieżkę
cmd-copy-names = Kopiuj nazwy do schowka
cmd-terminal = Terminal tutaj
cmd-settings = Ustawienia…
cmd-toggle-theme = Jasny lub ciemny motyw
cmd-manual = Podręcznik użytkownika
cmd-help = Skróty klawiszowe
cmd-check-updates = Sprawdź nową wersję
cmd-quit = Zakończ
mac-services = Usługi
mac-hide = Ukryj Ultimate Commander
mac-hide-others = Ukryj pozostałe
mac-show-all = Pokaż wszystkie

options = Opcje
append = Dołącz
overwrite-smaller = Zastąp wszystkie mniejsze
overwrite-larger = Zastąp wszystkie większe
policy-smaller = Zastąp mniejsze
policy-larger = Zastąp większe
conflict-target = Cel
conflict-source = Źródło
conflict-newer = nowszy
conflict-larger = większy
only-files = Tylko pliki tego typu:
only-files-not-here = Plików dodawanych do archiwum nie można ograniczyć do jednego typu.
pack-each = Każdy plik lub katalog do osobnego archiwum
totals = { $files }, { $dirs }, { $size }
totals-on-disk = Na dysku: { $size }
totals-counting = obliczanie…
directories = { $count ->
    [one] { $count } katalog
    [few] { $count } katalogi
   *[many] { $count } katalogów
}
totals-unreadable = { $count ->
    [one] Nie można odczytać { $count } katalogu.
    [few] Nie można odczytać { $count } katalogów.
   *[many] Nie można odczytać { $count } katalogów.
}
only-differences = Tylko różnice
swap-sides = Zamień strony
mask-help = Maska, np. *.rs; *.toml | target\ :
mask-keep = Zachowaj tę maskę
mask-kept = Maska pozostanie na górze listy.
mask-removed = Maska nie jest już zachowana.
lister-file = Plik
lister-edit = Edycja
lister-view = Widok
lister-next = Następny plik
lister-previous = Poprzedni plik
go-to-place = Przejdź do…
go-to-place-help = Miejsce w pliku w procentach lub numer bajtu (także 0x…):
rename-search-replace = Szukaj i zamień
rename-case = Wielkość liter
rename-start-at = od
rename-old = Stara nazwa
rename-new = Nowa nazwa
rename-note = Uwaga
preset-save = Zapisz jako szablon…
preset-name = Nazwa szablonu:
preset-delete = Usuń szablon „{ $name }”
place-name = Stara nazwa
place-name-part = Znaki od 1 do 3 starej nazwy
place-ext = Stare rozszerzenie
place-counter = Licznik
place-parent = Nazwa katalogu
place-date = Data pliku: rok, miesiąc, dzień
place-time = Godzina pliku: godziny, minuty
copy = Kopiuj
select-all = Zaznacz wszystko
cmd-compare-dirs = Porównaj katalogi (zaznacz różnice)
cmd-save-selection = Zapamiętaj zaznaczenie
cmd-restore-selection = Przywróć zaznaczenie
cmd-only-marked = Tylko zaznaczone pliki
cmd-copy-paths = Kopiuj nazwy ze ścieżką
cmd-test-archive = Testuj archiwa
cmd-occupied-space = Zajęte miejsce…
cmd-dir-tree = Drzewo katalogów…
cmd-split-file = Podziel plik…
cmd-combine-files = Połącz pliki…
tree-help = Pisz, aby znaleźć katalog, strzałki rozwijają i zwijają.
dirs-equal = Po obu stronach są te same pliki.
test-choose = Wybierz archiwa do przetestowania.
job-test = Testowanie: { $what }
test-ok = Nie znaleziono błędów: { $what }
test-bad = Znalezione błędy: { $count }
split-choose = Ustaw kursor na pliku, który chcesz podzielić.
split-to = Podziel { $what } do katalogu:
split-size = Rozmiar części (B, KB, MB, GB):
job-split = Dzielenie: { $what }
combine-choose = Ustaw kursor na pierwszej części (nazwa.001).
combine-to = Połącz części ({ $count }) w plik:
job-combine = Łączenie: { $what }
dirs-differ = { $count ->
    [one] Zaznaczono { $count } plik.
    [few] Zaznaczono { $count } pliki.
   *[many] Zaznaczono { $count } plików.
}

# Errors: what is said before the message of the system or the server
error-not-found = nie znaleziono
error-permission = odmowa dostępu
error-exists = już istnieje
error-no-space = za mało miejsca
error-not-dir = to nie jest katalog
error-is-dir = to jest katalog
error-not-empty = katalog nie jest pusty
error-name = niedozwolona nazwa
error-unsupported = tutaj niemożliwe
error-cancelled = anulowano
error-login = logowanie nie powiodło się
error-connection = połączenie przerwane
error-disk-gone = dysk nie jest już podłączony
error-replaced = pod tą nazwą jest teraz inny plik; aby kontynuować z nowym, spróbuj ponownie
error-other-disk = w tym katalogu podłączony jest inny dysk; aby usunąć także jego zawartość, spróbuj ponownie
error-no-target = ten katalog nie istnieje, być może brakuje dysku; aby go utworzyć, spróbuj ponownie
error-archive-changed = inny program zmienił w międzyczasie archiwum, dlatego pozostało bez zmian
error-archive-stale = archiwum zmieniło się od czasu otwarcia; odśwież panel

# Warnings of file operations
warn-changed = { $path }: zmieniono od czasu porównania, pozostawiono bez zmian
warn-skipped = pominięto: { $error }
warn-name = { $path }: nazwa nieużywalna w systemie Windows: { $why }
warn-time = nie zachowano daty i godziny: { $error }
warn-permissions = nie zachowano uprawnień: { $error }
warn-kept = { $path }: zmieniono po skopiowaniu, zachowano
warn-exists = pominięto, cel istnieje: { $path }
warn-same-name = { $path }: plik o tej nazwie właśnie tam trafił, dlatego ten otrzymał numer
warn-source = { $path }: źródło zmieniło się podczas kopiowania
warn-special = pominięto plik specjalny: { $path }
warn-originals-missed = niektórych plików nie spakowano, dlatego oryginały pozostały
warn-originals-changed = pliki zmieniły się podczas pakowania, dlatego oryginały pozostały
warn-original-changed = { $path }: zmienił się podczas pakowania, dlatego oryginał pozostał
warn-connection = połączenie przerwane, kolejna próba: { $error }

# Warnings of the import
import-w-settings = { $name }: nie znaleziono ustawień
import-w-password = { $name }: nie można odczytać hasła
import-w-damaged = { $name }: hasło jest uszkodzone lub chronione innym hasłem głównym
import-w-protected = Hasła chronione hasłem głównym programu { $program }: { $count }. Wróć i podaj je, aby zaimportować hasła.
import-w-host = { $name }: brak nazwy serwera, pominięto
import-w-protocol = { $name }: ten protokół nie jest obsługiwany, pominięto
import-w-key-path = { $name }: klucz SSH { $key } ma ścieżkę systemu Windows, wybierz plik klucza ponownie
import-w-ppk = { $name }: pliki kluczy PuTTY (.ppk) trzeba przekonwertować do formatu OpenSSH
import-w-tunnel-empty = { $name }: tunel SSH nie ma serwera, uzupełnij go lub usuń tunel
import-w-tunnel = { $name }: tunel SSH działa tylko z SFTP i SCP, połączenie zostanie odrzucone
import-w-list = Lista katalogów jest zapisana w innym pliku: { $file }
import-w-not-dir = { $name }: to nie jest katalog, pominięto
import-w-windows-path = { $name }: { $path } to ścieżka systemu Windows
