# Українські тексти.
# General
ok = OK
cancel = Скасувати
save = Зберегти
delete = Видалити
rename = Перейменувати
skip = Пропустити
skip-all = Пропустити всі
retry = Повторити
stop = Зупинити
undo = Скасувати перейменування
next = Далі
change = Змінити
reset = Скинути
file = Файл
filter = Фільтр
mask = Маска
regex = Регулярний вираз
warnings = Попередження:
presets = Шаблони
preset-name-missing = Введіть назву шаблону.
loading = Завантаження…
invalid-value = Це значення неприпустиме.
not-found = Нічого не знайдено.
case-sensitive = Враховувати регістр
ignore-case = Не враховувати регістр
follow-links = Переходити за символічними посиланнями
files = { $count ->
    [one] { $count } файл
    [few] { $count } файли
   *[many] { $count } файлів
}
and-more = … і ще { $count }
invalid-date = «{ $text }» не є датою. Використовуйте РРРР-ММ-ДД або РРРР-ММ-ДД ГГ:ХХ.
no-terminal-here = У цьому місці не можна відкрити термінал.
no-commands-here = Команди виконуються лише в каталогах цього комп’ютера, а ця панель показує інше місце. Вашу команду збережено.
config-broken = Не вдалося прочитати налаштування, використано типові. Файл залишиться без змін, доки ви не збережете налаштування.
    { $error }

# Main menu
menu-files = Файли (&F)
menu-mark = Позначення (&M)
menu-commands = Команди (&C)
menu-net = Мережа (&N)
menu-show = Вигляд (&S)
menu-options = Налаштування (&O)
menu-help = Довідка (&H)

# Panels
column-name = Назва
column-ext = Розш.
column-size = Розмір
column-date = Дата
column-attr = Атрибути
dir-mark = <DIR>
branch-mark = [з підкаталогами]
free-of = вільно { $free } з { $total }
volume-eject = Вийняти
volume-disconnect = Від’єднати
ejected = { $name } тепер можна від’єднати.
eject-failed = Не вдається від’єднати { $name }
disk-gone = { $path }: диск більше не під’єднано.
status-line = { $bytes } / { $all } у { $files } / { $allfiles } файлах, { $dirs } / { $alldirs } каталогів
quick-search = Пошук: { $text }
history-empty = Інших каталогів ще немає
about-text = Ultimate Commander { $version }
    Двопанельний файловий менеджер для Linux, macOS і Windows.
    Ліцензія: GNU GPL, версія 2 або новіша. Значки: Lucide (ISC).
hotlist-add = Додати поточний каталог…
hotlist-remove = Вилучити поточний каталог
hotlist-name = Назва в списку вибраного
tab-lock = Закріпити вкладку
tab-close-others = Закрити інші вкладки
jobs-running = { $count ->
    [one] Виконується { $count } операція
    [few] Виконуються { $count } операції
   *[many] Виконується { $count } операцій
}
mask-dirs = Також каталоги
quit-title = Вийти
quit-edited = Ці файли змінено тут, але не збережено назад:
quit-running = { $count ->
    [one] Ще виконується { $count } операція з файлами.
    [few] Ще виконуються { $count } операції з файлами.
   *[many] Ще виконується { $count } операцій з файлами.
}
quit-cancel-jobs = Скасувати їх і вийти

# File operations
queue = У чергу
background = У тлі
on-conflict = Якщо ціль існує:
overwrite = Перезаписати
overwrite-all = Перезаписати всі
overwrite-older = Перезаписати всі старіші
rename-all = Перейменувати всі
policy-ask = Запитувати
policy-older = Перезаписувати старіші
policy-rename = Перейменовувати
copy-to = Копіювати { $what } до:
move-to = Перемістити { $what } до:
verify-copy = Перевірити скопійовані файли
copy-security = Копіювати дозволи NTFS
copy-access = Копіювати списки доступу (ACL)
keep-structure = Зберегти структуру каталогів
no-trash-here = На цьому диску немає кошика.
delete-to-trash = Перемістити { $what } до кошика?
delete-forever = Остаточно видалити { $what }? Цю дію не можна скасувати.
make-dir-help = Новий каталог; a/b створює вкладені, a|b кілька:
conflict-exists = Ціль уже існує:
conflict-changed = Відколи ви відкрили файл, хтось змінив його там:
conflict-new-name = Нова назва:
archive-read-only = Змінювати можна лише архіви ZIP.
pack-to = Запакувати { $what } до:
pack-kind = Формат:
pack-level = Стиснення:
level-store = Без стиснення
level-fast = Швидке
level-normal = Звичайне
level-best = Найкраще
pack-password = Пароль (ZIP і 7z, необов’язково):
pack-no-password = Пароль можуть мати лише архіви ZIP і 7z.
pack-overwrite = Замінити наявний архів
pack-move = Перемістити до архіву (видалити запаковані файли)
unpack-to = Розпакувати { $what } до:
unpack-own-dir = Кожен архів до окремого каталогу
unpack-password = Пароль, якщо архів його має:
archive-password = Пароль архіву
archive-encrypted = { $name } захищено паролем.
wrong-password = Неправильний пароль для { $name }.
password = Пароль
checksum-kind = Алгоритм:
checksum-to = Контрольні суми, { $what } (розширення буде додано):
not-a-checksum-file = Виберіть файл контрольних сум (.md5, .sha256, …).
sums-ok = { $count ->
    [one] Перевірено { $count } файл, усе гаразд.
    [few] Перевірено { $count } файли, усе гаразд.
   *[many] Перевірено { $count } файлів, усе гаразд.
}
sums-bad = Не пройшли перевірку { $bad } з { $count } файлів:
sum-mismatch = { $name }: інший вміст
sum-unreadable = { $name }: { $error }
no-permissions-here = Тут не можна змінювати дозволи.
permissions-octal = Дозволи (вісімкові):
values-differ = (різні)
file-owner = Власник
file-group = Група
file-others = Інші
may-read = Читання
may-write = Запис
may-execute = Виконання
special-bits = Особливі
invalid-octal = Введіть три або чотири цифри від 0 до 7.
owner-needs-root = Лише адміністратор може встановити власника або чужу групу.
set-modified = Змінити дату й час:
time-now = Зараз
apply-to-all = Файли й каталоги
apply-to-files = Лише файли
apply-to-dirs = Лише каталоги
apply-exact = Установити всі показані значення, а не лише змінені
as-administrator = Виконати як адміністратор (запитає пароль)
nothing-changes = Нічого не зміниться.
nothing-chosen = Немає файлу для роботи. Позначте файли або наведіть курсор на один із них.
same-directories = Обидві панелі показують той самий каталог.
will-change = Зміниться: { $what }
dos-readonly = Лише читання
dos-hidden = Прихований
file-locked = Заблокований
dos-system = Системний
dos-archive = Архівний
dos-compressed = Стиснений
access-full = Повний доступ
access-modify = Змінення
access-read-execute = Читання й виконання
access-read = Читання
access-write = Запис
access-special = Особливі
access-denied = Заборонено: { $what }
access-inherited = успадковано
access-reset = Лише дозволи батьківського каталогу
access-edit = Редагувати дозволи…
permissions-deep = Разом із підкаталогами
upload = Вивантажити
edit-read-only = Файли не можна зберігати безпосередньо в архіві. Змінений файл залишається тут: { $copy }
upload-changed-title = Файл змінено
upload-changed = Зберегти змінений файл назад до { $path }?

# Jobs
job-copy = Копіювання: { $what }
job-move = Переміщення: { $what }
job-delete = Видалення: { $what }
job-pack = Пакування: { $what }
job-unpack = Розпакування: { $what }
job-checksum = Контрольні суми: { $what }
job-verify = Перевірка: { $what }
job-permissions = Дозволи: { $what }
job-fetch = Завантаження: { $name }
job-upload = Вивантаження: { $name }
job-search = Пошук: { $what }
job-compare = Порівняння { $left } і { $right }
job-sync = Синхронізація { $left } і { $right }
job-waiting = { $title }: очікує відповіді. Клацніть, щоб вирішити.
job-warnings = { $title }: попередження
job-done = { $title }: готово
job-done-warnings = { $title }: готово, попереджень: { $count }
progress-files = { $done } / { $total } файлів, { $bytes } / { $all }
progress-left = залишилося { $time }
pause = Призупинити
resume = Продовжити
state-paused = Призупинено
state-queued = У черзі
state-running = Виконується
state-waiting = Очікує відповіді
state-done = Готово
state-failed = Помилка: { $error }
state-cancelled = Скасовано
speed-limit = Обмеження швидкості
speed-limit-help = Байтів за секунду, наприклад 500K або 10M; порожньо — без обмеження:
clear-finished = Прибрати завершені
no-jobs = Немає операцій з файлами.
decide = Вирішити…
move-up = Угору
move-down = Униз
start-now = Почати зараз

# Servers
connect = З’єднати
connection = З’єднання
connection-new = Нове…
connection-edit = Редагувати…
connection-copy = Дублювати…
connection-delete = Видалити з’єднання { $name }?
connection-exists = З’єднання з такою назвою вже є в цій папці.
connection-changed = З’єднання тим часом змінили або видалили, тому нічого не збережено.
connection-name = Назва:
connection-folder = Папка (Робота/Сервери):
no-connections = Немає з’єднань.
protocol = Протокол:
host = Сервер:
host-missing = Введіть сервер.
port = Порт (порожньо: типовий):
invalid-port = Порт має бути числом до 65535.
user = Користувач:
no-password = Не зберігати паролі
unchanged-if-empty = порожньо: без змін
key-file = Файл приватного ключа:
passphrase = Пароль ключа
passphrase-of = Пароль ключа { $file }
use-agent = Використовувати агент SSH
remote-dir = Віддалений каталог:
local-dir = Локальний каталог:
ftp-passive = FTP: пасивний режим
ftp-ascii = FTP: текстовий режим (ASCII)
dav-path = Шлях на сервері (Nextcloud: remote.php/dav/files/КОРИСТУВАЧ):
s3-bucket = Бакет (порожньо: усі):
s3-region = Регіон (порожньо: за сервером):
s3-bucket-in-host = Бакет є частиною імені сервера (бакет.сервер)
s3-keys = Користувач — це ідентифікатор ключа доступу, пароль — секретний ключ. Без них можна читати лише загальнодоступні бакети.
jump-host = Проміжний сервер SSH (користувач@сервер:порт):
jump-key = Файл ключа для проміжного сервера:
connect-failed = Не вдалося з’єднатися
connected = З’єднано з { $name }. Сервер є в списку дисків.
not-for-shell = Цю назву не можна безпечно використати в командному рядку.
not-connected = Цю панель не з’єднано із сервером.
login = Вхід
login-refused = Сервер відхилив вхід. Спробуйте ще раз.
trust = Довіряти
trust-title = Невідомий сервер
trust-key = Ключ сервера { $host } ще не відомий. Перш ніж довіритися йому, порівняйте відбиток.
trust-certificate = Не вдалося перевірити сертифікат сервера { $host }. Перш ніж довіритися йому, порівняйте відбиток.
master-password = Головний пароль:
password-again = Пароль ще раз:
passwords-differ = Паролі порожні або різні.
change-password = Головний пароль…
vault-create = Захист з’єднань
vault-create-help = З’єднання й паролі зберігаються зашифрованими. Виберіть головний пароль; його неможливо відновити.
vault-unlock = Розблокувати з’єднання
vault-keychain = Запам’ятати в системному сховищі ключів
vault-lock = Заблокувати
vault-locked = З’єднання заблоковано.
vault-changed = Інша запущена програма змінила сховище. Заблокуйте його, знову розблокуйте й повторіть зміну.
quick-view-large = Файл на сервері завеликий для швидкого перегляду. Відкрийте його клавішею F3.
vault-wrong-password = Неправильний пароль або пошкоджений файл.
export = Експортувати
export-what = Експортувати:
export-all = Усі з’єднання
export-folder = Папку { $name }
export-mode = Паролі:
export-encrypted = Додати, зашифрувати файл
export-plain = Не додавати, звичайний текст
export-password = Пароль до файлу:
exported = { $count ->
    [one] Експортовано { $count } з’єднання.
    [few] Експортовано { $count } з’єднання.
   *[many] Експортовано { $count } з’єднань.
}
file-exists = Файл уже існує.
import-help = Total Commander (wcx_ftp.ini, wincmd.ini), WinSCP (WinSCP.ini або експорт .reg) чи файл, експортований звідси (.ucvault, .json).
import-password = Пароль зашифрованого файлу .ucvault або головний пароль Total Commander чи WinSCP:
import-wrong-master = Це не головний пароль цього файлу. Залиште поле порожнім, щоб імпортувати без паролів.
import-nothing = Файл не містить з’єднань.
import-preview = Що буде імпортовано
import-found = З’єднання: { $connections }, вибрані каталоги: { $dirs }
import-duplicates = Якщо назва існує:
import-done = Додано або замінено: { $added }, пропущено: { $skipped }

# Lister
view-text = Текст
view-image = Зображення
view-encoding = Кодування
view-wrap = Переносити рядки
find = Знайти
find-next = Знайти далі
find-text = Текст:
find-hex = Шістнадцяткові байти (0D 0A)
selection-too-large = Виділений фрагмент завеликий для буфера обміну.

# Search
search-general = Загальні
search-advanced = Додатково
search-name = Шукати:
search-in = Шукати в:
search-depth = Підкаталоги:
search-archives = Шукати в архівах
search-marked = Лише в позначених каталогах
search-text = Знайти текст:
whole-words = Цілі слова
search-negate = Без цього тексту
search-size = Розмір:
search-nowhere = Не вказано каталог для пошуку.
search-among = Лише у знайдених файлах ({ $count })
search-everywhere = Знову шукати всюди
search-in-found = Шукати у знайдених
search-new = Новий пошук
search-attributes = Атрибути (– не має значення):
search-help = Назви: кілька масок розділяйте пробілом або крапкою з комою, * замінює будь-що, ? один символ. Маски після | пропускаються, наприклад *.rs *.toml | target\.
    Місця: кілька каталогів розділяйте крапкою з комою.
    Текст: регулярний вираз шукається в кожному рядку окремо; у шістнадцятковому вигляді вводьте пари цифр, наприклад 50 4B 03 04.
    Для атрибутів риска означає, що вони не мають значення, порожнє поле — що файл не повинен їх мати.
    Стрілками вгору та вниз перебираються попередні значення.
encoding-missing = Виберіть принаймні одне кодування.
choose-directory = Вибрати каталог
choose-file = Вибрати файл
drives = Диски
all-drives = Усі диски
depth-all = Усі рівні
depth-none = Лише цей каталог
depth-levels = { $count ->
    [one] { $count } рівень
    [few] { $count } рівні
   *[many] { $count } рівнів
}
text-hex = Шістнадцятковий
date-older = Старіші за:
date-format = РРРР-ММ-ДД ГГ:ХХ
earlier-values = Попередні значення
close = Закрити
copy-path = Копіювати назву зі шляхом
copy-all-paths = Копіювати все знайдене
date-between = Дата між:
date-newer = Не старіші за:
minutes = хвилин
hours = годин
days = днів
weeks = тижнів
months = місяців
years = років
attr-directory = Каталог
attr-symlink = Посилання
attr-hidden = Прихований
attr-readonly = Лише читання
attr-executable = Виконуваний
duplicates = Знайти дублікати:
same-name = Однакова назва
same-size = Однаковий розмір
same-content = Однаковий вміст
search-start = Почати пошук
search-status = Знайдено: { $found }   файлів: { $files }   каталогів: { $dirs }   не прочитано: { $errors }
search-finished = Пошук завершено, знайдено: { $count }. Клацніть, щоб показати результати.
search-stopped = Пошук не завершено, поки що знайдено: { $count }. Клацніть, щоб показати результати.
go-to-file = Перейти до файлу
feed-to-listbox = На панель

# Multi-rename
cannot-rename-here = Тут не можна перейменовувати файли.
rename-name-mask = Маска назви
rename-ext-mask = Розширення
rename-search = Шукати:
rename-replace = Замінити на:
rename-first-only = Лише перший збіг
rename-in-ext = Також у розширенні
rename-counter = Лічильник
rename-step = крок
rename-digits = цифр
invalid-counter = Лічильник потребує цілих чисел.
case-unchanged = Регістр без змін
case-lower = усі малі літери
case-upper = УСІ ВЕЛИКІ ЛІТЕРИ
case-first = Перша літера
case-words = Кожне Слово
rename-start = Перейменувати
rename-status = До перейменування: { $changes }, проблем: { $errors }
rename-unchanged = без змін
rename-duplicate = та сама назва двічі
rename-exists = уже існує
rename-invalid = неприпустима
nothing-to-rename = Немає чого перейменовувати.
nothing-to-undo = Немає чого скасовувати.
renamed-all = Усі файли перейменовано.
rename-undone = Останнє перейменування скасовано.
rename-rolled-back = Нічого не перейменовано.
rename-stuck = Ці назви не вдалося повернути:
edit-names = Редагувати назви…
edit-names-help = Назви відкрито в текстовому редакторі, по одній у рядку. Змініть їх, збережіть файл, а потім завантажте його.
edit-names-load = Завантажити
edit-names-count = Файл повинен мати стільки рядків: { $wanted }, а має: { $found }.

# Compare
compare-choose = Виберіть два файли або по одному на кожній панелі.
files-equal = Файли однакові.
differences = { $count ->
    [one] { $count } відмінність
    [few] { $count } відмінності
   *[many] { $count } відмінностей
}
different-bytes = { $count ->
    [one] { $count } відмінний байт
    [few] { $count } відмінні байти
   *[many] { $count } відмінних байтів
}
next-difference = Наступна відмінність
previous-difference = Попередня відмінність
ignore-blanks = Не враховувати пробіли
compare-binary = Двійкове

# Synchronize
sync-subdirs = Підкаталоги
sync-by-content = За вмістом
sync-ignore-time = Не враховувати дату
sync-asymmetric = Асиметрично (праворуч буде копія лівої сторони)
sync-compare = Порівняти
sync-start = Синхронізувати
sync-nothing = Немає чого синхронізувати.
sync-confirm = Файлів для копіювання: { $copy }, для видалення: { $delete }
sync-empty-side = Увага: { $path } порожній, тому файли з іншого боку буде видалено.
sync-trash = Переміщувати видалені файли до кошика, якщо він є
sync-status = → { $right }   ← { $left }   ✗ { $delete }   ≠ { $undecided }   = { $equal }   з одного боку: { $single }   показано: { $shown } з { $all }
sync-to-right = Копіювати праворуч →
sync-to-left = ← Копіювати ліворуч
sync-delete-left = Видалити ліворуч
sync-delete-right = Видалити праворуч
sync-ignore = Не чіпати
sync-suggested = Повернутися до пропозиції
sync-for-all = Усі показані: { $action }
sync-only-marked = Лише позначені на панелях
sync-show = Показати:
sync-pairs = з обох боків
sync-singles = з одного боку
sync-show-right = Файли, що копіюються зліва направо
sync-show-left = Файли, що копіюються справа наліво
sync-show-equal = Однакові файли
sync-show-different = Різні файли, щодо яких потрібне рішення
sync-show-pairs = Файли, які є з обох боків
sync-show-singles = Файли, які є лише з одного боку

# Settings
language = Мова:
system-language = Як у системі
theme = Тема:
theme-light = Світла
theme-dark = Темна
file-icons = Значки файлів:
icons-system = Системні
icons-simple = Прості
icons-none = Немає
key-profile = Сполучення клавіш:
profile-native = Рідні для системи
strict-ctrl = Залишити Ctrl як Ctrl (інакше Cmd)
mac-function-keys = Щоб F1–F12 працювали без Fn, увімкніть у «Системні параметри» › «Клавіатура» параметр «Використовувати клавіші F1, F2 тощо як стандартні функціональні клавіші».
editor = Редактор (порожньо: типовий у системі):
terminal-program = Термінал (порожньо: типовий у системі):
confirm-delete = Підтверджувати видалення
use-clone = Клонувати файли там, де диск це дозволяє
direct-io-from = Оминати кеш системи від (МБ, 0: ніколи):
buffer-size = Буфер копіювання (КБ):
vault-lock-minutes = Блокувати з’єднання через (хвилини, 0: ніколи):
config-file = Файл налаштувань: { $path }
press-key = Натисніть нове сполучення, Esc скасовує
shortcut-taken = { $keys } більше не запускає «{ $command }».
shortcut-conflict = { $keys } призначено двічі: діє «{ $kept }», а «{ $ignored }» — ні.
page-look = Вигляд
page-files = Файли на панелях
page-control = Клавіатура й миша
page-operations = Операції
page-history = Вкладки й історія
page-connections = З’єднання
theme-system = Як у системі
list-font = Шрифт списків файлів
font = Шрифт:
font-default = Типовий
font-size = Розмір:
shown-bars = Показувати в головному вікні
bar-tools = Панель інструментів
bar-volumes = Диски
bar-tabs = Вкладки
bar-line = Командний рядок
bar-keys = Функціональні клавіші
size-format = Розміри:
sizes-bytes = Байти
sizes-kilobytes = Кілобайти
sizes-auto = Автоматично
type-colors = Кольори за назвою
type-colors-help = Лише для файлів. Діє перша маска, що підходить.
mark-with = Позначати файли:
mark-profile = Як сполучення клавіш
mark-right = Правою кнопкою
mark-left = Лівою кнопкою
shortcuts = Сполучення клавіш
shortcuts-at-once = Зміни сполучень діють одразу.
advanced = Додатково
startup = Під час запуску відкрити:
startup-last = Останні вкладки
startup-fixed = Ці каталоги
startup-left = Ліворуч:
startup-right = Праворуч:
startup-empty = Порожньо: домашній каталог.
history = Історія
history-directories = Відвідані каталоги:
history-fields = Значення кожного поля в діалогах:
history-none = 0: нічого не запам’ятовується.
clear-history = Очистити історію
history-cleared = Готово. Збережені маски залишилися.
net-timeout = Обмеження часу (секунди):
net-retries = Спроб після втрати з’єднання:
net-passive = FTP: пасивний режим для нових з’єднань
net-new-only = Обмеження часу діє для серверів, з’єднаних від цього моменту.
version-new = Доступна версія { $version } (у вас { $installed }).
version-newest = У вас найновіша версія ({ $version }).
version-news = Що нового
version-page = Відкрити сторінку завантаження
version-weekly = Раз на тиждень перевіряти нову версію (запит до GitHub)
number-between = { $name }: введіть число від { $from } до { $to }.
show-dates = Дати:
apply = Застосувати
add = Додати
remove = Вилучити

# Commands
cmd-switch-panel = Перейти на іншу панель
cmd-cursor-up = Курсор угору
cmd-cursor-down = Курсор униз
cmd-page-up = Сторінка вгору
cmd-page-down = Сторінка вниз
cmd-cursor-home = Перший файл
cmd-cursor-end = Останній файл
cmd-select-up = Позначити й угору
cmd-select-down = Позначити й униз
cmd-open = Відкрити
cmd-go-up = Батьківський каталог
cmd-go-root = Кореневий каталог
cmd-toggle-select = Позначити файл
cmd-toggle-select-size = Позначити файл, обчислити розмір каталогу
cmd-select-mask = Позначити за маскою…
cmd-unselect-mask = Зняти позначення за маскою…
cmd-invert-selection = Обернути позначення
cmd-select-all = Позначити все
cmd-unselect-all = Зняти всі позначення
cmd-select-same-ext = Позначити те саме розширення
cmd-view = Перегляд
cmd-edit = Редагувати
cmd-copy = Копіювати
cmd-move = Перемістити
cmd-rename-inline = Перейменувати
cmd-make-dir = Новий каталог
cmd-delete = Видалити
cmd-delete-permanent = Видалити остаточно
cmd-volumes-left = Список дисків ліворуч
cmd-volumes-right = Список дисків праворуч
cmd-refresh = Оновити
cmd-swap-panels = Поміняти панелі місцями
cmd-same-path = Той самий каталог на іншій панелі
cmd-open-in-left = Відкрити на лівій панелі
cmd-open-in-right = Відкрити на правій панелі
cmd-history-back = Назад
cmd-history-forward = Уперед
cmd-hotlist = Вибрані каталоги
cmd-new-tab = Нова вкладка
cmd-close-tab = Закрити вкладку
cmd-next-tab = Наступна вкладка
cmd-prev-tab = Попередня вкладка
cmd-quick-filter = Швидкий фільтр
cmd-toggle-hidden = Показувати приховані файли
cmd-sort-name = Упорядкувати за назвою
cmd-sort-ext = Упорядкувати за розширенням
cmd-sort-size = Упорядкувати за розміром
cmd-sort-date = Упорядкувати за датою
cmd-sort-none = Не впорядковувати
cmd-sort-reverse = Зворотний порядок
cmd-view-brief = Стислий вигляд
cmd-view-full = Докладний вигляд
cmd-dir-history = Відвідані каталоги
cmd-main-menu = Головне меню
cmd-about = Про програму
cmd-dir-sizes = Обчислити розміри каталогів
cmd-branch-view = Показати разом із підкаталогами
cmd-quick-view = Швидкий перегляд
cmd-search = Пошук…
cmd-multi-rename = Групове перейменування…
cmd-sync-dirs = Синхронізувати каталоги…
cmd-compare-content = Порівняти файли…
cmd-checksum = Створити контрольні суми…
cmd-verify-checksum = Перевірити контрольні суми
cmd-pack = Запакувати…
cmd-unpack = Розпакувати…
cmd-permissions = Дозволи й власник…
cmd-attributes = Атрибути…
cmd-properties = Властивості…
cmd-package-contents = Показати вміст пакета
cmd-map-drive = Під’єднати мережевий диск…
cmd-transfers = Фонові передачі
cmd-connections = З’єднання…
cmd-disconnect = Від’єднатися
cmd-import = Імпортувати з’єднання…
cmd-command-line = Командний рядок
cmd-insert-name = Назву файлу в командний рядок
cmd-insert-path = Шлях у командний рядок
cmd-edit-path = Редагувати шлях
cmd-copy-names = Копіювати назви в буфер обміну
cmd-terminal = Термінал тут
cmd-settings = Налаштування…
cmd-toggle-theme = Світла або темна тема
cmd-manual = Посібник користувача
cmd-help = Сполучення клавіш
cmd-check-updates = Перевірити нову версію
cmd-quit = Вийти
mac-services = Служби
mac-hide = Сховати Ultimate Commander
mac-hide-others = Сховати інші
mac-show-all = Показати всі

options = Параметри
append = Дописати
overwrite-smaller = Перезаписати всі менші
overwrite-larger = Перезаписати всі більші
policy-smaller = Перезаписувати менші
policy-larger = Перезаписувати більші
conflict-target = Ціль
conflict-source = Джерело
conflict-newer = новіший
conflict-larger = більший
only-files = Лише файли цього типу:
only-files-not-here = Файли, що додаються до архіву, не можна обмежити одним типом.
pack-each = Кожен файл або каталог до окремого архіву
totals = { $files }, { $dirs }, { $size }
totals-on-disk = На диску: { $size }
totals-counting = підрахунок…
directories = { $count ->
    [one] { $count } каталог
    [few] { $count } каталоги
   *[many] { $count } каталогів
}
totals-unreadable = { $count ->
    [one] Не вдається прочитати { $count } каталог.
    [few] Не вдається прочитати { $count } каталоги.
   *[many] Не вдається прочитати { $count } каталогів.
}
only-differences = Лише відмінності
swap-sides = Поміняти сторони
mask-help = Маска, наприклад *.rs; *.toml | target\ :
mask-keep = Зберегти цю маску
mask-kept = Маска залишиться вгорі списку.
mask-removed = Маску вилучено зі збережених.
lister-file = Файл
lister-edit = Редагування
lister-view = Вигляд
lister-next = Наступний файл
lister-previous = Попередній файл
go-to-place = Перейти до…
go-to-place-help = Місце у файлі у відсотках або номер байта (також 0x…):
rename-search-replace = Пошук і заміна
rename-case = Великі й малі літери
rename-start-at = від
rename-old = Стара назва
rename-new = Нова назва
rename-note = Примітка
preset-save = Зберегти як шаблон…
preset-name = Назва шаблону:
preset-delete = Видалити шаблон «{ $name }»
place-name = Стара назва
place-name-part = Символи з 1 по 3 старої назви
place-ext = Старе розширення
place-counter = Лічильник
place-parent = Назва каталогу
place-date = Дата файлу: рік, місяць, день
place-time = Час файлу: години, хвилини
copy = Копіювати
select-all = Виділити все
cmd-compare-dirs = Порівняти каталоги (позначити відмінності)
cmd-save-selection = Запам’ятати позначення
cmd-restore-selection = Відновити позначення
cmd-only-marked = Лише позначені файли
cmd-copy-paths = Копіювати назви зі шляхом
cmd-test-archive = Перевірити архіви
cmd-occupied-space = Зайняте місце…
cmd-dir-tree = Дерево каталогів…
cmd-split-file = Розділити файл…
cmd-combine-files = Об’єднати файли…
tree-help = Вводьте назву, щоб знайти каталог, стрілки розгортають і згортають.
dirs-equal = З обох боків однакові файли.
test-choose = Виберіть архіви для перевірки.
job-test = Перевірка: { $what }
test-ok = Помилок не знайдено: { $what }
test-bad = Знайдено помилок: { $count }
split-choose = Наведіть курсор на файл, який потрібно розділити.
split-to = Розділити { $what } до каталогу:
split-size = Розмір частини (B, KB, MB, GB):
job-split = Розділення: { $what }
combine-choose = Наведіть курсор на першу частину (назва.001).
combine-to = Об’єднати частини ({ $count }) у файл:
job-combine = Об’єднання: { $what }
dirs-differ = { $count ->
    [one] Позначено { $count } файл.
    [few] Позначено { $count } файли.
   *[many] Позначено { $count } файлів.
}

# Errors: what is said before the message of the system or the server
error-not-found = не знайдено
error-permission = доступ заборонено
error-exists = уже існує
error-no-space = недостатньо місця
error-not-dir = це не каталог
error-is-dir = це каталог
error-not-empty = каталог не порожній
error-name = неприпустима назва
error-unsupported = тут неможливо
error-cancelled = скасовано
error-login = не вдалося ввійти
error-connection = з’єднання втрачено
error-disk-gone = диск більше не під’єднано
error-replaced = тепер під цією назвою інший файл; щоб продовжити з ним, повторіть спробу
error-other-disk = у цьому каталозі підключено інший диск; щоб видалити і його вміст, повторіть спробу
error-no-target = цього каталогу немає, можливо, бракує диска; щоб створити його, повторіть спробу
error-archive-changed = інша програма тим часом змінила архів, тому його залишено без змін
error-archive-stale = архів змінився після відкриття; оновіть панель

# Warnings of file operations
warn-changed = { $path }: змінено після порівняння, залишено без змін
warn-skipped = пропущено: { $error }
warn-name = { $path }: назву не можна використати у Windows: { $why }
warn-time = дату й час не збережено: { $error }
warn-permissions = дозволи не збережено: { $error }
warn-kept = { $path }: змінено після копіювання, залишено
warn-exists = пропущено, ціль існує: { $path }
warn-same-name = { $path }: файл із цією назвою щойно туди потрапив, тому цей отримав номер
warn-source = { $path }: джерело змінилося під час копіювання
warn-special = пропущено спеціальний файл: { $path }
warn-originals-missed = деякі файли не запаковано, тому оригінали залишено
warn-originals-changed = файли змінилися під час пакування, тому оригінали залишено
warn-original-changed = { $path }: змінився під час пакування, тому оригінал залишено
warn-connection = з’єднання втрачено, нова спроба: { $error }

# Warnings of the import
import-w-settings = { $name }: налаштувань не знайдено
import-w-password = { $name }: не вдається прочитати пароль
import-w-damaged = { $name }: пароль пошкоджено або захищено іншим головним паролем
import-w-protected = Паролів, захищених головним паролем { $program }: { $count }. Поверніться та введіть його, щоб імпортувати їх.
import-w-host = { $name }: немає імені сервера, пропущено
import-w-protocol = { $name }: цей протокол не підтримується, пропущено
import-w-key-path = { $name }: ключ SSH { $key } має шлях Windows, виберіть файл ключа знову
import-w-ppk = { $name }: файли ключів PuTTY (.ppk) потрібно перетворити у формат OpenSSH
import-w-tunnel-empty = { $name }: тунель SSH не має сервера, заповніть його або вилучіть тунель
import-w-tunnel = { $name }: тунель SSH працює лише з SFTP і SCP, з’єднання буде відхилено
import-w-list = Список каталогів зберігається в іншому файлі: { $file }
import-w-not-dir = { $name }: не каталог, пропущено
import-w-windows-path = { $name }: { $path } — це шлях Windows
