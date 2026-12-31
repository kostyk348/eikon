<p align="center"><img src="docs/icon.svg" width="88" height="88" alt="eikon icon"></p>

<p align="center"><img src="docs/banner.svg" alt="eikon" width="100%"></p>

<p align="center"><img src="docs/badge-rust.svg" alt="rust 0.1.0"> <img src="docs/badge-version.svg" alt="version 0.1.0"> <img src="docs/badge-license.svg" alt="MIT"> <img src="docs/badge-tests.svg" alt="tests 65 checks"> <img src="docs/badge-stack.svg" alt="riscv64 · qemu"></p>

# eikon

**Гомоиконичное ядро: образ — это программа, программа — это образ.**

Ядро под RISC-V, загружается под OpenSBI в QEMU без своего бутлоадера, без крейтов, без аллокатора; на
bare-metal включён Sv39 MMU (identity-map ядра + отдельное адресное пространство U-mode гостя с U-битом
только на его страницах; на host-сборке MMU нет — это честно написано в «Чего здесь нет»). Внутри — один тип значения: форма. Код — форма, состояние — форма, ошибка — форма, capability —
форма. Печать и чтение формы — интерфейс ядра, а не отладочный вывод.

Живое: **REPL по serial**, **компилятор в байткод** (в 2,1 раза быстрее обхода дерева на вызовах),
**генерации на диске** (virtio-blk, переживают перезагрузку), **прерывания и вытеснение**: таймер Sstc
забирает процессор каждую миллисекунду, каждая задача живёт на своём стеке, контракт (обещанный дедлайн
против фактического) считается после каждой задачи. **Гость в U-mode тоже задача планировщика**: тик
прерывает его из U-mode, кадр сохраняется на его ядерном стеке (30 GPR + sepc + sstatus + user sp),
satp переключается вместе с задачей; крутящийся в бесконечном цикле гость вытесняется и отменяется по
дедлайну, а вышедший гость возвращает свои страницы.

```text
$ tools/run.sh
eikon 0.1.0 - a homoiconic kernel
the image is the program; the program is the image
hart 0, riscv64, Sv39 mmu, no allocator, no crates
mmu: Sv39 on, satp mode = 8 (kernel identity-mapped)
virtio-blk: 8192 sectors
image restored from disk: generation 1

=== boot self-test ===
[1] the image is text, and text is the image
  PASS boot image reads as eight forms
  PASS print -> read yields the same form
[2] the language runs: recursion, closures, let
  PASS (fact 10) = 3628800
  PASS (fib 15) = 610
  PASS (sq 7) = 49 (closure)
[3] the same forms, compiled: bytecode runs the boot image
  PASS compiled (fact 10) = 3628800
  PASS compiled (fib 15) = 610
  PASS compiled (sq 7) = 49
[4] state is a form: commit, audit, rollback
  PASS rollback republishes the old root
[5] authority is a capability, not a number
  PASS a forged handle is refused
[6] speed: tree-walk against bytecode, same forms
  (fib 12) x50 = 23k calls
    tree-walk : 124 ms, 187345 calls/s
    bytecode  : 58 ms, 395632 calls/s
[7] the image on disk: generations survive a reboot
  PASS what came back is what was saved
[8] deadlines: the scheduler picks by promise, not by turn
  PASS three tasks spawned, each with its own stack
  PASS the preemptive run finished without error
  PASS no task stack ran into the scheduler (.bss canary intact)
  PASS the timer fired and the tasks were interrupted
  PASS all three ran to completion
  PASS the earliest deadline ran first, then the next, then the furthest
  PASS the tight task was preempted more than once
  PASS a task that can no longer make its deadline yields to one that can
  PASS one broken promise, counted and named
  edge: promised 4 ms, took 2 ms in 2 slices -> kept
  tight: promised 12 ms, took 26 ms in 20 slices -> MISSED
  loose: promised 300 ms, took 4 ms in 4 slices -> kept
  order started: edge -> tight -> loose
  order finished: edge -> loose -> tight
  timer ticks: 30, context switches: 26, decisions by deadline: 3
  PASS cancel: a task that missed is stopped, not just counted
  PASS cancel: it was dropped close to its deadline, not after finishing
  PASS cancel: the outcome was published as a generation
  PASS retry: the task ran twice - the second time with a bigger budget
  PASS retry: the second budget was enough, so the promise was kept
  PASS retry: the report says so, and it is readable as a form
  last report (the root, printed): (report (t 0 retried 8 5 5))
[9] what the machine is made of
  generations 5 (root 6, parent index 3), capabilities 1
  cons cells 29211, symbols 23, closures 9, code blocks 16, constants 53

[10] a guest: a static Linux-ABI ELF in U-mode
  elf: 2 segments, 123 bytes, entry 2214592512
  PASS the guest ELF parses: RISC-V, ET_EXEC, segments inside the window
hello from a Linux ELF, served by eikon
second syscall, same context
  PASS the guest ran in U-mode and its output went through write(2)
  PASS the guest's exit code came back to the kernel
  PASS every syscall was served by the kernel
  PASS the guest's run is published as a generation
  root now: (guest syscalls 3 exit 7 elf 5696)

=== PASS (failures: 0) ===
```

65 проверок без диска, все зелёные: [`docs/boot-log.txt`](docs/boot-log.txt). Гейт одной командой: `tools/check.sh`
(собирает, загружает, падает, если самопроверка не прошла; отдельно требует PASS доказательств изоляции
гостя и вытеснения U-mode).

## Что уже работает

| | |
|---|---|
| **REPL** | `tools/repl.sh program.eikon` — формы читаются, исполняются, печатаются: `(sq 11) → 121`, `(commit …) → 6`, `(audit) → (5 3 2 1)`, ошибки как `! EINVAL: integer expected` |
| **Два движка** | обход дерева и компилятор в байткод; замыкание хранит и формы, и код, поэтому движки могут вызывать функции друг друга |
| **Скорость** | `(fib 12)`: 187k вызовов/с обходом, **396k вызовов/с** байткодом; `(+ 1 2)`: 1,35M форм/с у обоих (QEMU TCG, один hart) |
| **Поколения** | `commit` / `audit` / `rollback` / `root` / `gen` — старое поколение остаётся адресуемым |
| **Диск** | virtio-blk (legacy и modern): `(save)` пишет образ, следующая загрузка печатает `image restored from disk: generation N` |
| **Власть** | capability handle, выкованный секретом ядра; подделка отвергается |
| **Прерывание** | `stvec` + ассемблерный трамплин на 288 байт: 30 регистров, `sepc`, `sstatus`, user sp; `sscratch` меняет стек при входе из U-mode; таймер — Sstc/`stimecmp` или SBI |
| **Вытеснение** | у каждой задачи свой стек (1 МиБ), переключение контекста — это просто другой указатель стека; тик забирает процессор каждую миллисекунду, в том числе у U-mode |
| **EDF** | выбор по ближайшему дедлайну, а не по очереди; задача, которая уже не успевает, уступает той, что ещё может успеть; U-mode гость — такая же задача в общей таблице `MAX_TASKS=4` |
| **Срыв как решение** | `(policy 'keep\|'cancel\|'retry)`: опоздавшую можно остановить, дать второй бюджет (×8) или оставить доигрывать; отмена/выход/трап гостя освобождают его таблицы страниц и помечают страницы окна свободными |
| **Гость** | настоящий статический RISC-V ELF в U-mode: `write(2)`, `exit(2)` и ещё три вызова по номерам Linux; `exit` возвращается в ядро; гость-задача вытесняется таймером и делит CPU с другими гостями и S-mode задачами |
| **Linux ABI (T1)** | Rust std + musl, статически, встроен в ядро (`assets/linux_hello.elf`, 383 КБ): Linux-вход процесса — `argc/argv/envp` и полный `auxv` (`AT_PHDR/PHENT/PHNUM/PAGESZ/BASE/FLAGS/ENTRY/UID/EUID/GID/EGID/RANDOM/HWCAP/CLKTCK/PLATFORM/EXECFN`, `AT_SYSINFO_EHDR=0`) на стеке, выровненном на 16; `AT_RANDOM` — 16 ненулевых байт. Обслужены 40+ syscall'ов riscv64 (asm-generic номера), ошибки — отрицательный `-errno` в `a0`. Дифференциальный харнесс `tools/linux_abi.sh`: тот же ELF под `qemu-riscv64` и под eikon — stdout побайтово и exit code 42 совпадают |
| **Срыв как значение** | после каждого прогона публикуется поколение `(report (t <i> <вердикт> <обещано> <заняло> <срезов>) …)` — срыв видно снаружи, как всё остальное |
| **Контракты** | `(spawn "имя" deadline-ms fn)` + `(sched-run)`: обещанное против фактического, нарушение считается и называется |

Диск пережил перезагрузку — `tools/persist.sh`, лог в [`docs/persist-demo.txt`](docs/persist-demo.txt):

```text
=== boot 1: commit a form and save the image ===
> (commit (list 'plant 42 7))
=> 6
> (save)
=> 12
=== boot 2: the same disk, nothing typed ===
virtio-blk: 8192 sectors
image restored from disk: generation 1
```

## Что это за штука

| Unix/Linux | eikon |
|---|---|
| программа компилируется в бинарь, данные живут отдельно | программа — это форма; то, что она печатает, читается обратно в ту же форму |
| состояние — изменяемые структуры и файлы | состояние — форма; изменение публикует новое поколение, старое остаётся адресуемым |
| права — uid и биты доступа | власть — capability handle, выкованный из секрета ядра |
| у каждой подсистемы свой формат (ioctl, sysfs, netlink) | один формат на всё: печатный текст форм |
| сборка мусора — коллектор с паузами | память — bump-арена; «сборка» = откат указателя после коммита |
| shell снаружи ядра | читатель и печататель форм — и есть интерфейс ядра |

Дух — Temple OS: одна машина, один язык, всё видно, код в RAM, никаких слоёв между программой и
железом. Не Temple OS — в коде: здесь есть capability-власть и неизменяемые поколения, потому что это
единственные две вещи, которые наши собственные работы (документное состояние, контракты, доказательства)
показали как необходимые.

## Сборка, запуск, доказательства

Нужны `rustc` с таргетом `riscv64gc-unknown-none-elf` и `qemu-system-riscv64`:

```text
rustup target add riscv64gc-unknown-none-elf
tools/run.sh              # собрать и загрузить
tools/check.sh            # загрузить и потребовать 'PASS (failures: 0)' (код возврата)
tools/repl.sh prog.eikon  # прогнать файл форм через REPL
tools/persist.sh          # две загрузки на одном диске: образ пережил перезагрузку
```

С диском: `-drive file=disk.img,format=raw,if=none,id=d0 -device virtio-blk-device,drive=d0`.
Ноль зависимостей: `[dependencies]` пуст, `cargo build --offline` проходит без предупреждений.

## Две цели сборки

Один и тот же код (значения, читатель, печататель, вычислитель, компилятор, образ) собирается дважды:

```text
tools/check.sh   # ядро под RISC-V в QEMU: загрузка + 65 проверок (изоляция, вытеснение, Linux ABI T1)
tools/host.sh    # то же ядро как программа Linux: 12 проверок + фаззинг
tools/host.sh fuzz 20000   # 20k случайных входов в читатель, 20k случайных форм на print->read
```

Хостед-сборка — не эмулятор и не «урезанное ядро»: это те же исходники под `x86_64-unknown-linux-gnu`,
где трап-хендлер, планировщик, диск и гость заменены заглушками, которые честно отвечают
`ENOSYS`/`ENODEV`. Взамен парсер и вычислитель попадают под обычный отладчик, `overflow-checks` и
фаззер — за секунды вместо часов в QEMU. Ловит всё, что живёт в значениях и формах; не видит ничего,
что живёт в трапах, стеке и железе.

```text
=== PASS (0 failures) ===
parser fuzz: 20000 inputs, 0 panics
roundtrip fuzz: 20000 forms, 0 mismatches
```

## Раскладка

```text
src/val.rs       значение и куча: арена, интернирование, mark/rewind
src/read.rs      текст -> форма
src/print.rs     форма -> текст (канонический: одно написание на значение)
src/eval.rs      обход дерева: форма на входе, форма на выходе
src/bytecode.rs  компилятор в линейный код + стековая VM
src/image.rs     поколения, commit/rollback/audit, capability
src/store.rs     образ на диске: печать формы в секторы и обратно
src/virtio.rs    virtio-mmio block: legacy и modern, опросом, без прерываний
src/mmu.rs       Sv39: таблицы страниц, identity-map ядра, адресное пространство гостя
src/sched.rs     контракты: EDF, замер обещания, счётчик нарушений
src/serial.rs    16550 UART: единственный драйвер ввода-вывода
src/user.rs      гость: ELF-загрузчик, вход в U-mode, обслуживание syscall'ов
host/           ядро как программа Linux: те же модули + заглушки, фаззинг
user/hello/      сам гость: no_std-бинарь, syscall'ы по номерам Linux (0x8400_0000)
user/spin/       занятый гость: пишет и крутится в бесконечном цикле (0x8440_0000)
user/bad/        враждебный гость: пишет в адрес ядра — должен получить трап (0x84c0_0000)
user/linux/      T1-гость: Rust std + musl static, адрес 0x8400_0000; собирается без riscv64-gcc (clang + rust-lld + musl с -mcmodel=medany)
assets/hello.elf его ELF, вшитый в ядро через include_bytes!
assets/spin.elf  ELF busy-гостя для доказательства вытеснения U-mode
assets/bad.elf   ELF враждебного гостя для проверки изоляции
assets/linux_hello.elf T1 musl-static ELF (T0/T1-лестница, дифференциальный прогон)
src/linux.rs     syscall-таблица riscv64 (asm-generic), -errno, brk/mmap/auxv-семантика
tools/build-linux-guest.sh  сборка T1-гостя (musl 1.2.5 medany + rust std musl)
tools/linux_abi.sh  qemu-riscv64 vs eikon: stdout побайтово + exit code
src/main.rs      загрузка, самопроверка, REPL
```

## Чего здесь нет (честно)

- **MMU только на bare-metal**: Sv39 включён в ядре под QEMU (identity-map ядра + отдельное адресное
  пространство гостя). Host-сборка — обычная программа Linux, у неё нет Sv39, и она не притворяется:
  модуль `mmu` в неё не компилируется.
- **Нет отдельного адресного пространства на процесс**: Sv39-таблица у каждого гостя своя, но окно
  гостя общее — 16 МиБ, гость занимает в нём непересекающийся диапазон страниц (виртуальный адрес =
  физический). Произвольный VA, `mmap`/COW/ленивых страниц нет; `brk` по-прежнему плоский.
- **Пределы M2**: `MAX_TASKS=4` — фиксированная таблица; нет ожидания/`wait4`, `sleep`/`wake`;
  FPU-контекст в трамплине не сохраняется (только целочисленные регистры); гость может занять только
  заранее слинкованный им диапазон окна; страницы окна не вытесняются на диск.
- **Linux ABI — честная ступень T1, не полный Linux**: обслужены `write/writev/read/readv`,
  `exit/exit_group`, `brk`, `mmap/munmap/mprotect/madvise` (только anonymous, внутри заранее
  зарезервированных диапазонов окна; `munmap`/`mprotect` принимаются без перестройки PTE),
  `set_tid_address/set_robust_list`, `getrandom` (timing-PRNG, не CSPRNG), `uname` (release 6.1.0-eikon),
  `getuid/geteuid/getgid/getegid` (1000/1001), `getpid/gettid/getppid`, `clock_gettime/clock_getres/
  gettimeofday`, `rt_sigaction/rt_sigprocmask/sigaltstack` (принимаются, доставки сигналов нет),
  `sched_getaffinity/sched_yield`, `prlimit64`, `getcwd`, `readlinkat`, `openat/close/lseek/fstat/
  newfstatat/ioctl/faccessat/fcntl` (только `/`, `/dev/null`, `/dev/zero`, `/dev/urandom`,
  `/proc/self/exe`), `ppoll`, `futex` (single-thread wait/wake-заглушка), `rseq`/`clone`/`clone3`/
  `execve`/`wait4`/`riscv_hwprobe` → `-ENOSYS`. Нет дерева файлов, `statx`, `getdents64`, `/proc/self/maps`,
  vDSO, `PT_INTERP`/ld.so, потоков и настоящих сигналов.
- **T2 (glibc static) не прогнан**: в окружении нет riscv64 glibc sysroot/тулчейна; честно отложен.
  T1 (musl-static, Rust std) собран через rustup target `riscv64gc-unknown-linux-musl` + clang/lld и
  musl 1.2.5, пересобранный с `-mcmodel=medany` (штатный `libc.a` собран medlow и не адресует окно
  eikon на 0x8400_0000).
- **Политика на задачу**: `policy` — общий переключатель машины, а не атрибут `(spawn …)`; отменённая
  задача теряет свою работу целиком (контрольных точек нет), а повтор — это второй прогон с нуля.
- **Блокировок между задачами**: общее состояние (куча, образ) защищено только выключением прерываний на
  время записи, а не спинлоками; гонок нет потому, что hart один.
- Сети, чисел с плавающей точкой, FPU-сейва в трамплине, строк переменной длины.
- Сборщика мусора: только арена и `rewind` (в неизменяемой модели это и есть сборка).
- Очередей ввода-вывода: один запрос за раз, опросом.

## Куда растёт

1. **Политика на задачу и контрольные точки** — `(spawn "n" deadline fn :cancel)`, чтобы решение было
   частью контракта, и возобновление с последней точки вместо повторного прогона с нуля.
2. **Capability на syscall/устройство** — U-mode + Sv39 уже есть; осталось сделать capability
   единственным правом на вызов и устройство, а не только на `open`.
3. **Сеть** — virtio-net тем же способом, что диск.
4. **Поколенческие арены** — освобождать арену целиком при коммите.

Лицензия MITPA-1.3.
