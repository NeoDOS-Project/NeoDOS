# NeoCfg — Panel de Control de NeoDOS

> **Versión:** v0.1
> **Estado:** Diseño completo
> **Versión de NeoDOS:** v0.56.3+ (Power usa la API de planes del Power Manager; Locale usa el runtime i18n NLTv3)
> **Precedencia:** Este documento es la especificación. No se implementa código hasta aprobación.

---

## 1. Research

### 1.1 Auditoría de subsistemas existentes

| Subsistema | Estado actual | APIs públicas disponibles | Documento de diseño |
| --- | --- | --- | --- |
| **Object Manager** | ✅ Completo (ObType 0–22, RAX 40–48) | `ob_open`, `ob_create`, `ob_query_info`, `ob_set_info`, `ob_enum`, `ob_wait`, `ob_destroy` | `docs/kernel/objects.md` |
| **Registry (Cm)** | ✅ Completo (RAX 50–59, cell-based hive) | `cm_open_key`, `cm_create_key`, `cm_query_value`, `cm_set_value`, `cm_enum_key`, `cm_enum_value`, `cm_delete_key`, `cm_flush_key` | `docs/registry/registry.md` |
| **Service Manager** | ✅ Completo (ObType::Service=20, RAX 47) | `sys_ob_service` con START/STOP/RESTART/QUERY_STATUS/SET_CONFIG | `docs/kernel/syscalls.md` |
| **Keyboard layout** | ✅ Completo (ObInfoClass::KeyboardLayout=14, ObSetInfoClass::KeyboardLayout=5) | `ob_query_info(KeyboardLayout)`, `ob_set_info(KeyboardLayout)` | `docs/kernel/objects.md` |
| **System info** (Version, Memory, CPU, DateTime, Drives) | ✅ Completo via `\Global\Info\*` objects | `ob_open` + `ob_query_info` con clases 7–11 | `docs/kernel/objects.md` |
| **Power Manager** | ✅ Implementado (`\System\PowerManager`, ObType=21) | `ob_power_shutdown/reboot`, `ob_power_plan_info`, `ob_power_set_plan/policy` (info/set classes 54/41/42) | `docs/services/power-manager.md` |
| **i18n/Locale** | ✅ Implementado (`libneodos/src/i18n.rs`, `libnlt`) | Runtime NLTv2/v3, fallback chain, `nxlocale`, comando `LOCALE` | `docs/userland/nlt.md` |
| **Users/Groups/Security** | ❌ Parcial (SAM database, Token/ACL, pero sin sesiones ni grupos completos) | USR-P1a+1b+1c+1d en roadmap v0.51 | `docs/security/security.md` |
| **Storage/NeoFS** | ✅ Parcial (NeoFS v2, FSCK, volume label) | `ob_query_info(VolumeLabel=16)`, `ob_set_info(SetVolumeLabel=9)`, `sys_fsck` | `docs/filesystem/overview.md` |

### 1.2 Patrón de aplicaciones Ring 3 existentes

Las 52 aplicaciones .NXE en `userbin/` siguen el mismo patrón:

```rust
#![no_std]
#![no_main]

#[no_mangle]
pub extern "C" fn _start() -> ! {
    // 1. Leer args (opcional)
    // 2. Usar libneodos::syscall, libneodos::io, libneodos::console
    // 3. libneodos::syscall::exit(0)
}
```

Dependen de `libneodos`, target `x86_64-unknown-none`, linker script `user.ld`, y se incluyen en la imagen vía `neodev/src/image.rs`.

### 1.3 APIs específicas para cada módulo de NeoCfg

| Módulo | APIs existentes | APIs necesarias (no existen) |
| --- | --- | --- |
| System | `ob_query_info(Version=8)`, `ob_query_info(Memory=10)`, `ob_query_info(CpuInfo=7)`, `ob_query_info(DateTime=9)`, `ob_open(\Global\Info\Drives)` + `ob_query_info(Drives=11)`, `ob_enum(\Ob\Process)` | Ninguna |
| Power | `ob_power_plan_info()`, `ob_power_set_plan()`, `ob_power_set_policy()`, `ob_power_shutdown()`, `ob_power_reboot()` (libneodos 0.7.0) | Ninguna |
| Locale | — | i18n runtime: `i18n_init()`, `i18n_load()`, `i18n_get()`, `i18n_available_locales()` |
| Keyboard | `ob_set_info(fd, KeyboardLayout=5, &[layout])`, `ob_query_info(fd, KeyboardLayout=14, &mut buf)` | Ninguna |
| Certificates | `libtrust::store::{system_entries, user_entries, import_all, remove}` (almacén de usuario en `\Registry\Machine\Software\NeoDOS\Trust`), `ob_query_info(ReadContent=15)` para leer el fichero a importar | Ninguna |
| About | `ob_query_info(Version=8)` (vía `\Global\Info\Version`) | Ninguna |

---

## 2. Problem Analysis

### 2.1 Limitación actual

NeoDOS carece de una **interfaz de configuración unificada**. Actualmente:

1. **Configuración dispersa**: cada aspecto se configura desde una herramienta diferente:
   - `KEYB US/SP` para el teclado (no hay `LANG` o `POWERCFG`)
   - `POWEROFF` para apagar (sin opción de plan de energía o reinicio)
   - Comandos de shell aislados (`PRI`, `KILL`, `VOL`, `LABEL`, `KEYB`) sin interfaz común
   - `neoinit` lee configuración del Registry directamente via `sys_cm_*`
   - `neotop` para procesos — herramientas independientes

2. **Sin panel de control**: no existe un punto de entrada único donde un administrador pueda:
   - Ver información del sistema
   - Cambiar el plan de energía
   - Modificar el idioma/teclado
   - Gestionar servicios

3. **Internacionalización ausente**: todos los mensajes de todas las aplicaciones están hardcodeados en inglés. No hay infraestructura para traducción.

4. **Sin preparación para GUI**: cada herramienta de consola existente gestiona su propia UI de forma ad-hoc. Una futura interfaz gráfica requeriría reescribir cada una.

### 2.2 Por qué las abstracciones existentes no resuelven el problema

- **NeoShell** es un intérprete de comandos genérico. Su propósito es ejecutar comandos, no agrupar configuración en flujos guiados (menús, wizard).
- **NeoReg** es un editor del Registry. Expone la complejidad interna (claves, valores, tipos). NeoCfg debe ocultar esa complejidad.
- **Los comandos individuales** (KEYB, VOL, PRI, etc.) operan cada uno sobre un subsistema. No hay coordinación entre ellos, ni interfaz consistente.
- **libneodos** proporciona las APIs de bajo nivel (ob_open, ob_set_info) pero no ofrece wrappers de alto nivel para "configurar teclado" o "ver estado del sistema".

NeoCfg llena este vacío: **una aplicación Ring 3 que consume las APIs públicas de libneodos y las presenta en una interfaz de menús coherente**, preparada para que una futura GUI reutilice exactamente la misma lógica.

---

## 3. Solution Design

### 3.1 Principios arquitectónicos

1. **Solo APIs públicas.** NeoCfg nunca accede al kernel directamente ni al Registry vía Cm. Toda operación usa libneodos.
2. **Separación UI/lógica.** Cada módulo expone un trait común `CfgModule`; la UI (menús) y la lógica (llamadas a libneodos) están separadas.
3. **Internacionalización nativa.** Desde el diseño, todos los textos visibles se cargan vía `i18n_get()`/`tr!()`. Ningún string literal en el código fuente.
4. **Preparado para GUI.** La lógica de los módulos (en `modules/`) es reutilizable por una futura GUI sin cambios. Solo la capa de presentación en `ui/` cambiaría.
5. **Modular por subsistema.** Cada módulo es independiente. Añadir uno nuevo no requiere modificar los existentes.

### 3.2 Arquitectura general

```text
NeoCfg (.NXE user binary)
│
├── main.rs                 ← Entry point, módulo de navegación principal
├── lib.rs                  ← CfgModule trait, tipos compartidos
│
├── ui/
│   ├── menu.rs             ← Renderizado de menús (título, opciones, navegación)
│   └── dialog.rs           ← Diálogos: input, confirmación, mensaje
│
├── modules/
│   ├── system.rs           ← Información del sistema (solo lectura)
│   ├── power.rs            ← Planes de energía (vía Power Manager API)
│   ├── locale.rs           ← Idioma del sistema (vía i18n runtime)
│   ├── keyboard.rs         ← Distribución de teclado (vía Ob API)
│   ├── about.rs            ← Versiones del sistema (solo lectura)
│   └── mod.rs              ← Registry de módulos (CfgModule trait impls)
│
├── i18n/                   ← Archivos .nlt por idioma (no código)
│   ├── en-US/
│   │   └── neocfg.nlt
│   └── es-ES/
│       └── neocfg.nlt
│
└── Cargo.toml              ← Dependencia: libneodos
```

### 3.3 `CfgModule` trait

```rust
/// Cada módulo de NeoCfg implementa este trait.
pub trait CfgModule {
    /// Nombre corto del módulo (clave i18n, ej. "module.system.name").
    fn name(&self) -> &'static str;

    /// Descripción breve (clave i18n, ej. "module.system.desc").
    fn description(&self) -> &'static str;

    /// Renderiza la interfaz del módulo y maneja la interacción.
    /// Retorna cuando el usuario sale (Esc o selección de salida).
    fn run(&self, ui: &mut MenuContext) -> CfgResult;
}
```

Cada módulo se registra en un `static MODULES: &[&dyn CfgModule]` en `modules/mod.rs`.

### 3.4 Menú principal

```text
=========================================
          tr!("neocfg.title")
          NeoCfg v0.1
=========================================

1.  tr!("module.system.name")     ← System
2.  tr!("module.power.name")      ← Power
3.  tr!("module.locale.name")     ← Locale
4.  tr!("module.keyboard.name")   ← Keyboard
5.  tr!("module.about.name")      ← About

A.  tr!("neocfg.about")

Q.  tr!("neocfg.exit")

=========================================
tr!("neocfg.select_hint") >
```

### 3.5 Navegación

| Tecla | Acción |
| --- | --- |
| `1`–`9`, `A` | Seleccionar módulo (por índice) |
| `Q`, `Esc` | Salir de NeoCfg / Volver al menú anterior |
| `↑`/`↓`, `Tab`/`Shift+Tab` | Navegar entre opciones (en diálogos list) |
| `Enter` | Confirmar selección |
| Dentro de un módulo: `Esc` | Volver al menú principal |

Implementación: usar `console::read_byte()` para captura de teclas individuales. No requiere readline.

### 3.6 Módulo System (solo lectura)

```text
===== tr!("module.system.title") =====

tr!("system.kernel_version"):  NeoDOS v0.51.3
tr!("system.build_date"):      2026-07-11
tr!("system.uptime"):          1d 3h 42m
tr!("system.cpu"):             Intel QEMU (fam 6, model 2)
tr!("system.cores"):           4
tr!("system.memory_total"):    1024 MB
tr!("system.memory_used"):     342 MB
tr!("system.memory_free"):     682 MB
tr!("system.drives"):
  C:  NE2   [NeoDOS]    256.0 MB  45% used
  A:  FAT32 [ESP]        64.0 MB  12% used
tr!("system.processes"):      7
tr!("system.services"):       4  (2 running)

[Esc] tr!("neocfg.back")
```

**Implementación**: llamadas secuenciales a `ob_query_info`:

- Version → `ob_open("\Global\Info\Version")` + `ob_query_info(Version=8)`
- Memory → `ob_open("\Global\Info\Memory")` + `ob_query_info(Memory=10)` → `MemInfo`
- CPU → `ob_open("\Global\Info\CpuInfo")` + `ob_query_info(CpuInfo=7)` → `CpuInfoFull`
- DateTime → `ob_open("\Global\Info\DateTime")` + `ob_query_info(DateTime=9)` → `DateTime` (para build date)
- Drives → `ob_open("\Global\Info\Drives")` + `ob_query_info(Drives=11)` → `[DriveInfo]`
- Processes → `ob_enum("\Ob\Process")` → count entries
- Services → `ob_enum("\Service")` + `ob_query_info(ServiceStatus=31)` por servicio

### 3.7 Módulo Power

Dependencia: **Power Manager implementado** (planes persistidos en
`SYSTEM\Power`; ver `docs/services/power-manager.md`).

```text
===== tr!("module.power.name") =====

  1. tr!("power.plan.balanced")            [*]
  2. tr!("power.plan.performance")
  3. tr!("power.plan.powersaver")
  4. tr!("power.shutdown")
  5. tr!("power.reboot")
```

El plan activo se marca en el menú (`power.plan.*.active`) y queda
preseleccionado; su índice es la posición 1–3.

**Implementación** (vía `PowerOps` en `libneocfg`, implementado por
`userbin/neocfg/src/neodos_platform.rs` sobre libneodos):

- `ob_power_plan_info()` → `active_index` (además de `plan_count` y `name`); el
  menú usa el índice para marcar el plan activo y los nombres traducidos.
- `ob_power_set_plan(index)` → cambia el plan activo (0=Balanced,
  1=Performance, 2=PowerSaver) y lo persiste en el Registry.
- `ob_set_info(PowerShutdown=37)` / `ob_set_info(PowerReboot=38)` para apagar y
  reiniciar.
- Si `\System\PowerManager` no existe (`ENOENT`) el módulo muestra
  `power.not.available`. Un fallo al aplicar un plan o una acción muestra
  `power.plan.failed` / `power.action.failed` sin abandonar NeoCfg ni hacer
  panic.

### 3.8 Módulo Locale

Dependencia: **i18n runtime implementado** (`docs/userland/nlt.md`).

```text
===== tr!("module.locale.title") =====

tr!("locale.current"):        es-ES
tr!("locale.available"):
  1. en-US
  2. es-ES  [*]
  3. ca-ES

tr!("locale.actions"):
  1. tr!("locale.change")
  2. tr!("locale.set_default")

[Esc] tr!("neocfg.back")
```

**Implementación** (vía i18n runtime, una vez implementado):

- `i18n_active_locale()` → muestra locale actual
- `i18n_available_locales()` → lista del directorio `C:\System\Locale\`
- Cambio: escribir `\Registry\Machine\System\CurrentControlSet\Control\Locale\Language` vía `cm_set_value`, luego `i18n_reload_all()`

**Hasta que i18n runtime exista**, este módulo muestra:

```text
tr!("locale.not_available")
```

### 3.9 Módulo Keyboard

Sin dependencias externas. Implementable inmediatamente con la API Ob existente.

```text
===== tr!("module.keyboard.title") =====

tr!("keyboard.current"):      tr!("keyboard.layout.sp")

tr!("keyboard.available"):
  1. tr!("keyboard.layout.us")      "en-US" — English (US)
  2. tr!("keyboard.layout.sp")      "es-ES" — Spanish (Spain)  [*]

tr!("keyboard.actions"):
  1. tr!("keyboard.change")

[Esc] tr!("neocfg.back")
```

**Implementación** (vía Ob API existente, mismo patrón que `userbin/neokey/`).
El layout se identifica por **nombre** (string NUL-terminado, p. ej. `"us"`,
`"es"`), no por índice numérico:

```rust
fn get_layout() -> String {
    let fd = sys_ob_open("\\Global\\Info\\Keyboard", ob_access::READ)?;
    let mut buf = [0u8; 64];
    let n = sys_ob_query_info(fd, ObInfoClass::KeyboardLayout, &mut buf)?;
    sys_close(fd)?;
    let end = buf[..n].iter().position(|&b| b == 0).unwrap_or(n);
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

fn set_layout(layout: &str) {
    let fd = sys_ob_open("\\Global\\Info\\Keyboard", ob_access::READ)?;
    sys_ob_set_info(fd, ObSetInfoClass::KeyboardLayout, layout.as_bytes())?;
    sys_close(fd)?;
}
```

### 3.10 Módulo About

Sin dependencias externas. Implementable inmediatamente.

```text
===== tr!("module.about.title") =====

tr!("about.neodos"):          NeoDOS v0.51.3
tr!("about.kernel"):          neodos-kernel v0.51.3
tr!("about.abi"):             v8 (syscall ABI)
tr!("about.arch"):            x86_64
tr!("about.neofs"):           NE2 v2
tr!("about.libneodos"):       v8 (NXL ABI table)
tr!("about.build"):           2026-07-11

[Esc] tr!("neocfg.back")
```

**Implementación**:

- Version → `ob_open("\Global\Info\Version")` + `ob_query_info(Version=8)` → string del kernel
- Valores fijos compilados: Syscall ABI (v8), arch, NeoFS version
- `libneodos::export::ABI_VERSION` (v8) para la NXL ABI table de libneodos

> **Nota:** el kernel no expone una *fecha de compilación* por el namespace Ob,
> así que la fila "Build date" se omite hasta que exista esa fuente. La versión
> del kernel ya incluye `git <rev>`.

### 3.11 Nuevos tipos/structs

**En `userbin/neocfg/src/lib.rs`:**

```rust
/// Resultado de una operación de módulo.
pub type CfgResult = Result<(), CfgError>;

pub enum CfgError {
    ModuleNotAvailable,     // El módulo requiere subsistema no implementado
    PermissionDenied,
    IoError(i64),
    UserCancelled,
}

/// Contexto de UI compartido entre módulos.
pub struct MenuContext {
    pub console: &'static dyn ConsoleAbiTable,
    pub should_exit: bool,
}

/// Claves i18n del módulo (resueltas vía tr!() en tiempo de compilación).
/// NO son un enum real — las claves son strings literales,
/// pero se documentan aquí para trazabilidad.
pub mod i18n_keys {
    // Navegación
    pub const TITLE: &str = "neocfg.title";
    pub const EXIT: &str = "neocfg.exit";
    pub const BACK: &str = "neocfg.back";
    pub const SELECT_HINT: &str = "neocfg.select_hint";
    pub const ABOUT: &str = "neocfg.about";

    // System
    pub const SYS_KERNEL_VERSION: &str = "system.kernel_version";
    pub const SYS_BUILD_DATE: &str = "system.build_date";
    pub const SYS_UPTIME: &str = "system.uptime";
    pub const SYS_CPU: &str = "system.cpu";
    pub const SYS_CORES: &str = "system.cores";
    pub const SYS_MEM_TOTAL: &str = "system.memory_total";
    pub const SYS_MEM_USED: &str = "system.memory_used";
    pub const SYS_MEM_FREE: &str = "system.memory_free";
    pub const SYS_DRIVES: &str = "system.drives";
    pub const SYS_PROCESSES: &str = "system.processes";
    pub const SYS_SERVICES: &str = "system.services";

    // Power
    pub const PWR_NOT_AVAILABLE: &str = "power.not_available";
    pub const PWR_PLAN_BALANCED: &str = "power.plan.balanced";
    pub const PWR_PLAN_BALANCED_ACTIVE: &str = "power.plan.balanced.active";
    pub const PWR_PLAN_PERFORMANCE: &str = "power.plan.performance";
    pub const PWR_PLAN_PERFORMANCE_ACTIVE: &str = "power.plan.performance.active";
    pub const PWR_PLAN_POWERSAVER: &str = "power.plan.powersaver";
    pub const PWR_PLAN_POWERSAVER_ACTIVE: &str = "power.plan.powersaver.active";
    pub const PWR_PLAN_FAILED: &str = "power.plan.failed";
    pub const PWR_ACTION_FAILED: &str = "power.action.failed";
    pub const PWR_SHUTDOWN: &str = "power.shutdown";
    pub const PWR_REBOOT: &str = "power.reboot";

    // Locale
    pub const LOC_CURRENT: &str = "locale.current";
    pub const LOC_AVAILABLE: &str = "locale.available";
    pub const LOC_CHANGE: &str = "locale.change";
    pub const LOC_DEFAULT: &str = "locale.set_default";
    pub const LOC_NOT_AVAILABLE: &str = "locale.not_available";

    // Keyboard
    pub const KBD_CURRENT: &str = "keyboard.current";
    pub const KBD_AVAILABLE: &str = "keyboard.available";
    pub const KBD_CHANGE: &str = "keyboard.change";

    // About
    pub const ABOUT_NEODOS: &str = "about.neodos";
    pub const ABOUT_KERNEL: &str = "about.kernel";
    pub const ABOUT_ABI: &str = "about.abi";
    pub const ABOUT_ARCH: &str = "about.arch";
    pub const ABOUT_NEOFS: &str = "about.neofs";
    pub const ABOUT_LIBNEODOS: &str = "about.libneodos";
    pub const ABOUT_BUILD: &str = "about.build";
}
```

### 3.12 Dependencia de subsistemas no implementados

| Módulo | Dependencia | Estado en roadmap | Acción en v0.1 |
| --- | --- | --- | --- |
| System | Ninguna | ✅ Listo | Implementar completo |
| Keyboard | Ninguna | ✅ Listo | Implementar completo |
| About | Ninguna | ✅ Listo | Implementar completo |
| Power | Power Manager (ObType=21, info/set classes 54/41/42, 37/38) | ✅ Implementado (#62) | Implementar completo |
| Locale | i18n runtime (libneodos/src/i18n.rs, NLT format) | NLTv3 implementado (`docs/userland/nlt.md`) | Mostrar `locale.not_available` + stub |

Los módulos mantienen la lógica de navegación y el menú, y muestran un texto informativo cuando falta su subsistema.

### 3.13 No se requieren nuevos ObType, syscalls ni info classes

NeoCfg no extiende el kernel. Es una aplicación Ring 3 que **consume** APIs existentes:

| Operación | API | RAX o clase |
| --- | --- | --- |
| Abrir información del sistema | `ob_open(\Global\Info\*)` + `ob_query_info` | RAX 40, 42 |
| Leer versión | `ob_query_info(Version=8)` | Clase 8 |
| Leer memoria | `ob_query_info(Memory=10)` | Clase 10 |
| Leer CPU | `ob_query_info(CpuInfo=7)` | Clase 7 |
| Leer unidades | `ob_query_info(Drives=11)` | Clase 11 |
| Enumerar procesos | `ob_enum(\Ob\Process)` | RAX 44 |
| Enumerar servicios | `ob_enum(\Service)` + `ob_query_info(ServiceStatus=31)` | RAX 44, clase 31 |
| Cambiar teclado | `ob_set_info(KeyboardLayout=5)` | Clase 5 |
| Leer teclado | `ob_query_info(KeyboardLayout=14)` | Clase 14 |
| Abrir Power Manager | `ob_open(\System\PowerManager)` | RAX 40 |
| Consultar plan | `ob_query_info(PowerPlanInfo=54)` | Clase 54 |
| Cambiar plan | `ob_set_info(PowerSetPlan=41)` | Clase 41 |
| Apagar | `ob_set_info(PowerShutdown=37)` | Clase 37 |
| Reiniciar | `ob_set_info(PowerReboot=38)` | Clase 38 |
| Leer Registry para locale (futuro) | `cm_open_key` + `cm_query_value` | RAX 50, 52 |
| Escribir Registry para locale (futuro) | `cm_set_value` | RAX 53 |

### 3.14 Archivos nuevos

| Ruta | Propósito | Líneas estimadas |
| --- | --- | --- |
| `userbin/neocfg/Cargo.toml` | Dependencia de libneodos, target config | 15 |
| `userbin/neocfg/src/main.rs` | Entry point, inicialización, bucle principal | 80 |
| `userbin/neocfg/src/lib.rs` | `CfgModule` trait, `CfgResult`, `MenuContext`, claves i18n | 60 |
| `userbin/neocfg/src/ui/menu.rs` | Renderizado de menú (título, opciones, selección) | 120 |
| `userbin/neocfg/src/ui/dialog.rs` | Diálogos: input, confirmación, mensaje informativo | 100 |
| `userbin/neocfg/src/modules/mod.rs` | Registry de módulos (`static MODULES`) | 30 |
| `userbin/neocfg/src/modules/system.rs` | Módulo System (información del sistema) | 100 |
| `libneocfg/src/modules/power.rs` | Módulo Power (planes, apagado, reinicio) | 80 |
| `userbin/neocfg/src/modules/locale.rs` | Módulo Locale (idioma, stub) | 60 |
| `userbin/neocfg/src/modules/keyboard.rs` | Módulo Keyboard (distribución de teclado) | 80 |
| `userbin/neocfg/src/modules/about.rs` | Módulo About (versiones) | 60 |
| `userbin/neocfg/user.ld` | Linker script para .NXE | 10 |
| `userbin/neocfg/.cargo/config.toml` | Target config | 5 |
| `userbin/neocfg/rust-toolchain.toml` | Toolchain config | 3 |
| `userbin/neocfg/i18n/en-US/neocfg.nlt` | Traducciones inglés (generado) | 50+ entradas |
| `userbin/neocfg/i18n/es-ES/neocfg.nlt` | Traducciones español (generado) | 50+ entradas |

**Total estimado: ~700 líneas de Rust + archivos de configuración + traducciones.**

### 3.15 Cambios a archivos existentes

| Archivo | Cambio |
| --- | --- |
| `neodev build` | Añadir `neocfg` al loop de build de user binaries |
| `neodev/src/image.rs` | Añadir `'neocfg'` a la lista de binarios |
| `roadmap/improvements.md` | Mover ADM-5 (`neocfg`) a `completed` cuando se implemente |
| `docs/userland/shell.md` | Añadir neocfg a la tabla de binarios (sección userbin/.NXE) |
| `docs/design/neocfg-design.md` (nuevo) | Este documento o un resumen |

---

## 4. Alternatives

### Alternative A: Extender NeoShell con subcomandos de configuración

**Descripción**: En lugar de crear un binario separado, añadir subcomandos a NeoShell: `CONFIG SYSTEM`, `CONFIG POWER`, `CONFIG KEYBOARD`.

**Rechazada porque**:

1. **Acoplamiento**: NeoShell se convertiría en un monolito de configuración, violando SRP. Cada nuevo módulo requeriría modificar NeoShell.
2. **Sin menús**: NeoShell es un REPL, no ofrece menús guiados. Habría que implementar un sistema de UI dentro de NeoShell.
3. **Reutilización GUI**: La futura interfaz gráfica no podría reutilizar la lógica incrustada en NeoShell.
4. **Complejidad de mantenimiento**: NeoShell ya tiene ~15 módulos internos (completion, pipeline, redir, env, etc.). Añadir configuración multiplica la complejidad.
5. **No hay precedente en NT**: Windows tiene `control.exe` separado de `cmd.exe`.

### Alternative B: Herramientas independientes por subsistema (ej. `powercfg.nxe`, `langcfg.nxe`, `kbdcfg.nxe`)

**Descripción**: Crear un binario .NXE separado para cada área de configuración, como ya se hace con `neokey.nxe`, `ipconfig.nxe`.

**Rechazada porque**:

1. **Fragmentación de la UX**: El usuario debe recordar múltiples comandos. No hay un punto de entrada único.
2. **Duplicación de UI**: Cada herramienta implementa su propia interfaz de usuario. NeoCfg centraliza la UI en `ui/menu.rs` y `ui/dialog.rs`, reutilizables.
3. **Dificultad de descubrimiento**: Un usuario nuevo no sabe qué herramientas existen ni qué hace cada una. NeoCfg ofrece un listado completo.
4. **Alineación con la visión**: El roadmap (`ADM-5+6: neocfg + neofs`) ya prevé una herramienta de administración unificada.
5. **No excluye herramientas independientes**: `neokey.nxe`, `ipconfig.nxe` pueden coexistir con NeoCfg, que las invoca o emula su funcionalidad.

### Alternative C: Aplicación GUI desde el inicio

**Descripción**: Saltar la fase de consola e implementar NeoCfg directamente como una aplicación gráfica con framebuffer/modo VESA.

**Rechazada porque**:

1. **NeoDOS no tiene subsistema gráfico**. No hay ventanas, widgets, ni event loop gráfico. Implementar GUI desde cero para NeoCfg sería desproporcionado.
2. **La filosofía de NeoDOS prioriza interfaz de consola en la serie 0.x** (establecido en `docs/architecture/vision.md`).
3. **La capa de presentación es reemplazable**: la arquitectura propuesta separa UI de lógica. La GUI futura reutilizará los módulos de `modules/` y solo reemplazará `ui/`.
4. **Time-to-market**: una versión de consola se implementa en días; una GUI requeriría meses de infraestructura previa.

---

## 5. Affected Components

| Subsistema | Impacto | Detalles |
| --- | --- | --- |
| **userbin/neocfg/** | **NUEVO** — Crear proyecto .NXE | 10+ archivos nuevos, ~700 líneas |
| **neodev build** | Bajo | Añadir `neocfg` al loop de build |
| **neodev/src/image.rs** | Bajo | Añadir `'neocfg'` a la lista de binarios |
| **libneodos** | Ninguno | NeoCfg consume APIs existentes. No requiere cambios. |
| **Kernel** | Ninguno | NeoCfg no extiende el kernel. No requiere cambios. |
| **Object Manager** | Ninguno | NeoCfg usa Ob API via libneodos. Sin nuevos ObTypes. |
| **Registry (Cm)** | Ninguno | NeoCfg no accede al Registry directamente. Los módulos que lo necesiten (Locale) usarán `cm_set_value` vía libneodos. |
| **Power Manager** | **Implementado** | El módulo Power consume la API de planes (`ob_power_plan_info`/`ob_power_set_plan`) y apagado/reinicio. |
| **i18n runtime** | **Dependencia futura** | El módulo Locale requiere i18n runtime. Hasta entonces, stub. |
| **Keyboard subsystem** | Ninguno | Ya implementado. NeoCfg lo consume. |
| **NeoShell** | Ninguno | NeoCfg es un .NXE independiente, invocable como `NEOCFG` desde NeoShell. Coexiste. |
| **Documentación** | Bajo | Actualizar `docs/userland/shell.md`. Nuevo `docs/design/neocfg-design.md` (este documento). |

---

## 6. API Contract

NeoCfg no define nuevas APIs kernel. Consume APIs existentes de libneodos. A continuación, el contrato de cada operación que NeoCfg realiza, con los wrappers que expondría (algunos ya existen, otros se añadirían a libneodos como helpers).

### 6.1 Helpers de libneodos (a añadir en versiones futuras)

```rust
/// Obtiene la versión del kernel como string.
/// fd interno: ob_open("\Global\Info\Version") + ob_query_info(Version)
pub fn sys_version() -> Result<[u8; 64], i64>;

/// Obtiene información de memoria del sistema.
/// fd interno: ob_open("\Global\Info\Memory") + ob_query_info(Memory)
pub fn sys_mem_info() -> Result<MemInfo, i64>;

/// Obtiene información completa de CPU.
/// fd interno: ob_open("\Global\Info\CpuInfo") + ob_query_info(CpuInfo)
pub fn sys_cpu_info() -> Result<CpuInfoFull, i64>;

/// Obtiene la lista de unidades montadas.
/// fd interno: ob_open("\Global\Info\Drives") + ob_query_info(Drives)
pub fn sys_drive_list() -> Result<[DriveInfo; 26], i64>;

/// Obtiene la fecha/hora del sistema.
/// fd interno: ob_open("\Global\Info\DateTime") + ob_query_info(DateTime)
pub fn sys_date_time() -> Result<DateTime, i64>;

/// Obtiene información de un servicio por fd de Ob service object.
pub fn sys_service_status(fd: u8) -> Result<ServiceStatus, i64>;
```

### 6.2 Funciones internas de NeoCfg (no públicas)

```rust
// === Módulo System ===
fn show_system_info(ui: &mut MenuContext) -> CfgResult;

// === Módulo Keyboard ===
fn get_current_layout() -> Result<u8, i64>;
fn set_layout(layout: u8) -> Result<(), i64>;
fn show_keyboard_menu(ui: &mut MenuContext) -> CfgResult;

// === Módulo About ===
fn show_about(ui: &mut MenuContext) -> CfgResult;

// === Módulo Power (implementado) ===
fn show_power_menu(ui: &mut MenuContext) -> CfgResult;

// === Módulo Locale (stub) ===
fn show_locale_menu(ui: &mut MenuContext) -> CfgResult;
```

### 6.3 Wrappers de Power Manager (implementados en libneodos 0.7.0)

```rust
/// Snapshot del plan activo: índice, número de planes, políticas y nombre.
pub fn ob_power_plan_info() -> Result<PowerPlanInfo, i64>;

/// Cambia el plan activo (0=Balanced, 1=Performance, 2=PowerSaver).
pub fn ob_power_set_plan(index: u32) -> Result<(), i64>;

/// Cambia una política del plan activo (`POWER_POLICY_*`).
pub fn ob_power_set_policy(policy_id: u32, value: u32) -> Result<(), i64>;

/// Apagado coordinado del sistema. No retorna en caso de éxito.
pub fn ob_power_shutdown() -> !;

/// Reinicio coordinado del sistema. No retorna en caso de éxito.
pub fn ob_power_reboot() -> !;
```

### 6.4 Wrappers de i18n (futuro, en libneodos)

Tal como se especifica en `docs/userland/nlt.md`:

```rust
pub fn i18n_init() -> Result<(), i64>;
pub fn i18n_load(app_name: &str) -> Result<(), i64>;
pub fn i18n_get(key: &str) -> &str;
pub fn i18n_active_locale() -> &str;
pub fn i18n_available_locales() -> Result<Vec<&str>, i64>;
pub fn i18n_reload_all();
```

---

## 7. Test Plan

### 7.1 Tests de navegación (invariante: el menú principal muestra todos los módulos registrados)

| # | Test | Expected |
| --- | --- | --- |
| 1 | NeoCfg inicia y muestra menú principal con módulos System, Power, Locale, Keyboard, Certificates, About | 6 opciones numeradas visibles |
| 2 | Pulsar `Q` o `Esc` en menú principal → NeoCfg termina con código 0 | `sys_exit(0)` |
| 3 | Pulsar `1` (System) → se ejecuta módulo System → `Esc` vuelve al menú principal | Navegación correcta |

### 7.2 Tests del módulo System (invariante: la información del sistema es correcta y no modifica estado)

| # | Test | Expected |
| --- | --- | --- |
| 4 | System muestra versión del kernel | Coincide con `ob_query_info(Version)` |
| 5 | System muestra uso de memoria | `used_kib + free_kib <= total_kib` (coherencia) |
| 6 | System muestra unidades montadas | Lista al menos `C:` presente |
| 7 | System no modifica ningún estado del sistema (solo lectura) | No se invoca `ob_set_info` en todo el módulo |

### 7.3 Tests del módulo Keyboard (invariante: cambiar layout cambia efectivamente el layout activo)

| # | Test | Expected |
| --- | --- | --- |
| 8 | Keyboard muestra layout actual | Coincide con `ob_query_info(KeyboardLayout)` |
| 9 | Seleccionar "en-US" → layout cambia a en-US | `ob_query_info(KeyboardLayout)` retorna `"en-US"` |
| 10 | Seleccionar "es-ES" → layout cambia a es-ES | `ob_query_info(KeyboardLayout)` retorna `"es-ES"` |
| 11 | Keyboard no modifica nada excepto `ob_set_info(KeyboardLayout)` | Solo se invoca la clase 5 |

### 7.4 Tests del módulo About (invariante: los datos de versión son consistentes)

| # | Test | Expected |
| --- | --- | --- |
| 12 | About muestra versión de NeoDOS | Contiene "v0." + números |
| 13 | About muestra arquitectura "x86_64" | Campo arch == "x86_64" |
| 14 | About muestra versión de NeoFS "NE2 v2" | Campo neofs contiene "NE2" |

### 7.5 Tests de degradación (invariante: sin subsistema se muestra un mensaje y no se crashea)

| # | Test | Expected |
| --- | --- | --- |
| 15 | Power muestra mensaje "not available" cuando Power Manager no existe | Sin crash; con Power Manager abre el menú de planes/apagar/reiniciar |
| 16 | Locale muestra mensaje "not available" cuando i18n runtime no existe | El stub no crashea, muestra texto informativo |
| 17 | `Esc` desde stub → vuelve al menú principal | Navegación correcta |

### 7.6 Tests de internacionalización (invariante: todos los textos visibles pasan por `tr!()`)

| # | Test | Expected |
| --- | --- | --- |
| 18 | `tr!("neocfg.title")` devuelve string no vacío | `&str` con contenido |
| 19 | `tr!("nonexistent.key")` devuelve `"nonexistent.key"` (fallback seguro) | Sin panic, sin crash |
| 20 | Enumerar todas las claves i18n de neocfg → cada una tiene entrada en los catálogos `en-US/es-ES/ca-ES/neocfg.toml` | No hay claves huérfanas (`check-i18n.sh`) |

### 7.7 Tests de integración (invariante: el binario se construye y ejecuta correctamente)

| # | Test | Expected |
| --- | --- | --- |
| 21 | `cargo build --release` en userbin/neocfg/ → `neocfg.nxe` generado | Exit code 0, archivo existe |
| 22 | El binario se incluye en la imagen de disco vía `neodev/src/image.rs` | `'neocfg'` en la lista |
| 23 | `NEOCFG` desde NeoShell → lanza NeoCfg | Proceso se ejecuta sin error |
| 24 | NeoCfg usa solo libneodos (verificar imports) | No `core::` raw syscalls; `CfgPlatform` es la única costura con el kernel |

---

## 8. Implementation Plan

### Step 1: Project scaffolding (0.5 day)

**Archivos:** todos en `userbin/neocfg/`

1. Crear estructura de directorios:

```text
userbin/neocfg/
├── Cargo.toml
   ├── rust-toolchain.toml
   ├── user.ld
   ├── .cargo/config.toml
   ├── src/
   │   ├── main.rs
   │   ├── lib.rs
   │   ├── ui/
   │   │   ├── mod.rs
   │   │   ├── menu.rs
   │   │   └── dialog.rs
   │   └── modules/
   │       ├── mod.rs
   │       ├── system.rs
   │       ├── power.rs
   │       ├── locale.rs
   │       ├── keyboard.rs
   │       └── about.rs
   └── i18n/
       ├── en-US/
       └── es-ES/
   ```

1. `Cargo.toml`: `libneodos = { path = "../../libneodos" }`
1. `main.rs`: entry point con `_start()`, inicialización, bucle de menú principal
1. `lib.rs`: `CfgModule` trait, `MenuContext`, tipos compartidos

### Step 2: UI framework (0.5 day)

**Archivos:** `src/ui/menu.rs`, `src/ui/dialog.rs`, `src/ui/mod.rs`

1. `menu.rs`: función `render_menu(title: &str, options: &[MenuOption]) -> Option<usize>`
   - Imprimir título centrado, línea separadora
   - Opciones numeradas con nombres traducidos
   - Capturar tecla vía `console::read_byte()`
   - Manejar `1`–`9`, `A`, `Q`, `Esc`
   - Retornar índice seleccionado o `None` (salir)
2. `dialog.rs`:
   - `show_message(title, lines)`: muestra texto informativo, espera tecla
   - `show_confirm(title, prompt) -> bool`: confirmación Sí/No
   - `show_input(title, prompt, buf)`: entrada de texto (usar `console::readline_buf`)
   - `show_error(title, message)`: mensaje de error + tecla para continuar

### Step 3: Module registry (0.25 day)

**Archivos:** `src/modules/mod.rs`

1. Definir `pub const MODULES: &[&dyn CfgModule] = &[...]` con los 5 módulos
2. Cada módulo es un `struct` vacío que implementa `CfgModule`
3. Los módulos muestran un mensaje informativo cuando falta su subsistema (Power sin gestor, Locale sin runtime)

### Step 4: Module About (0.25 day)

**Archivos:** `src/modules/about.rs`

1. `ob_open("\Global\Info\Version")` → `ob_query_info(Version)` → print version string
2. Valores fijos compilados: `env!("CARGO_PKG_VERSION")` para libneodos, constantes para Syscall ABI v8, arch x86_64, NE2 v2
3. Esperar tecla vía `console::read_byte()`, retornar

### Step 5: Module System (0.5 day)

**Archivos:** `src/modules/system.rs`

1. `ob_open("\Global\Info\Version")` → `ob_query_info(Version)` → print
2. `ob_open("\Global\Info\Memory")` → `ob_query_info(Memory)` → parse `MemInfo` → print
3. `ob_open("\Global\Info\CpuInfo")` → `ob_query_info(CpuInfo)` → parse `CpuInfoFull` → print
4. `ob_open("\Global\Info\DateTime")` → `ob_query_info(DateTime)` → print date
5. `ob_open("\Global\Info\Drives")` → `ob_query_info(Drives)` → iterate drives → print
6. `ob_enum("\Ob\Process")` → count → print
7. `ob_enum("\Service")` → iterate → `ob_query_info(ServiceStatus)` por servicio → print count + running
8. Esperar tecla, retornar

### Step 6: Module Keyboard (0.25 day)

**Archivos:** `src/modules/keyboard.rs`

1. `ob_open("\Global\Info\Keyboard")` → `ob_query_info(KeyboardLayout)` → get current
2. Mostrar menú con layouts disponibles (en-US=0, es-ES=1)
3. `ob_set_info(KeyboardLayout, &[layout])` si el usuario selecciona cambio
4. Esperar tecla, retornar

### Step 7: Module Power (implementado)

**Archivos:** `libneocfg/src/modules/power.rs`, `userbin/neocfg/src/neodos_platform.rs`

1. `ob_power_plan_info()` → plan activo, nombre e índice (1–3).
2. Si `\System\PowerManager` no existe (`ENOENT`) → `power.not.available`.
3. Menú de planes con el activo marcado, más apagado y reinicio.
4. `ob_power_set_plan(index)` al seleccionar un plan; errores → aviso sin salir.
5. `PowerShutdown`/`PowerReboot` para las acciones de apagado y reinicio.

### Step 8: Module Locale stub (0.25 day)

**Archivos:** `src/modules/locale.rs`

1. Mostrar `tr!("locale.not_available")`
2. Esperar tecla, retornar

### Step 9: Internationalization (1 day)

**Archivos:** `i18n/en-US/neocfg.nlt`, `i18n/es-ES/neocfg.nlt`

1. Crear archivos .nlt manualmente (formato NLT: magic + count + key_offsets + val_offsets + strings)
2. ~50 claves i18n para todos los textos visibles
3. Integrar `i18n_init()` + `i18n_load("neocfg")` en `main.rs` (con fallback si no existe)
4. Reemplazar todos los `write_str(b"...")` por `write_str(tr!("clave"))`

### Step 10: Build integration (0.25 day)

**Archivos:** `neodev build`, `neodev/src/image.rs`

1. Añadir `neocfg` al loop de build en `neodev build`
2. Añadir `'neocfg'` a la lista de binarios en `neodev/src/image.rs`
3. Verificar: `cargo build` en `neodos-kernel/` → genera `userbin/neocfg/target/x86_64-unknown-none/release/neocfg`

### Step 11: Tests (0.5 day)

**Archivos:** tests embebidos en cada módulo o test manual

1. Tests unitarios de UI: navegación, renderizado (simular input buffer)
2. Tests de módulos: verificar que las llamadas a libneodos son correctas
3. Compilar y verificar: `cargo build` + `neodev test`
4. Prueba manual en QEMU: ejecutar `NEOCFG`, navegar menús, verificar System/Keyboard/About

### Step 12: Documentation (0.5 day)

**Archivos:** `docs/design/neocfg-design.md` (este documento), `docs/userland/shell.md`, `roadmap/improvements.md`

1. Añadir entrada `neocfg` a la tabla de binarios en `docs/userland/shell.md`
2. Sincronizar con `scripts/sync-roadmap.sh sync` para marcar ADM-5 completado

### Total estimated effort: ~5 days

---

## Implementation status (v1)

- **System**, **Keyboard**, **Locale**, **Certificates**, **About** and **Power**
  are implemented. Power uses the Ob power-plan API
  (`ob_power_plan_info`/`ob_power_set_plan`) through `PowerOps`: the active
  plan is marked and preselected (one of the three built-in plans), selecting a
  plan applies and persists it, and shutdown/reboot are available. A missing
  Power Manager degrades to `power.not.available`; failed operations show a
  notice instead of exiting or panicking.
- `libneocfg` is UI-agnostic and host-tested (33 module/navigation tests); the
  NeoDOS target supplies data through `CfgPlatform`.
- QEMU walkthrough: kernel 0.56.0, System detail (CPU/memory/drives/processes/
  services) and Keyboard `es-ES` selection.
- `libneodos::sysinfo` provides the high-level system-info helpers used by the
  target.

## Appendix A: i18n keys for NeoCfg

```text
# Navigation
neocfg.title            = "NeoCfg — Control Panel"
neocfg.exit             = "Exit"
neocfg.back             = "Back"
neocfg.select_hint      = "Select an option"
neocfg.about            = "About NeoCfg"

# Module names
module.system.name      = "System"
module.system.desc      = "View system information"
module.power.name       = "Power"
module.power.desc       = "Manage power plans"
module.locale.name      = "Locale"
module.locale.desc      = "Configure system language"
module.keyboard.name    = "Keyboard"
module.keyboard.desc    = "Change keyboard layout"
module.about.name       = "About"
module.about.desc       = "System version information"

# System module
system.title            = "===== System Information ====="
system.kernel_version   = "Kernel version"
system.build_date       = "Build date"
system.uptime           = "Uptime"
system.cpu              = "CPU"
system.cores            = "CPU cores"
system.memory_total     = "Total memory"
system.memory_used      = "Used memory"
system.memory_free      = "Free memory"
system.drives           = "Drives"
system.processes        = "Processes"
system.services         = "Services"

# Power module
power.not_available          = "Power Manager is not available on this system"
power.plan.balanced          = "Balanced"
power.plan.balanced.active   = "Balanced (active)"
power.plan.performance       = "High performance"
power.plan.performance.active = "High performance (active)"
power.plan.powersaver        = "Power saver"
power.plan.powersaver.active = "Power saver (active)"
power.plan.failed            = "The power plan could not be changed"
power.action.failed          = "The power action could not be completed"
power.shutdown               = "Shut down"
power.reboot                 = "Reboot"

# Locale module
locale.title            = "===== System Language ====="
locale.current          = "Current language"
locale.available        = "Available languages"
locale.change           = "Change language"
locale.set_default      = "Set as default"
locale.not_available    = "Internationalization is not available on this system"

# Keyboard module
keyboard.title          = "===== Keyboard Layout ====="
keyboard.current        = "Current layout"
keyboard.available      = "Available layouts"
keyboard.change         = "Change layout"
keyboard.layout.us      = "en-US"
keyboard.layout.sp      = "es-ES"

# About module
about.title             = "===== About NeoDOS ====="
about.neodos            = "NeoDOS version"
about.kernel            = "Kernel version"
about.abi               = "ABI version"
about.arch              = "Architecture"
about.neofs             = "NeoFS version"
about.libneodos         = "libneodos version"
about.build             = "Build date"
```

---

## Addendum A — `libneocfg`: núcleo reusable por cualquier UI

> Este addendum **reemplaza** el layout de archivos de §3.14 y §8. La lógica de
> NeoCfg deja de vivir dentro de `userbin/neocfg` y pasa a una **librería propia**,
> para que varias UIs (la TUI actual y una futura GUI) reutilicen exactamente la
> misma lógica sin duplicarla.

### A.1 Motivación

El diseño original mezclaba UI y lógica dentro de `userbin/neocfg` (los módulos
llamaban a `write_str`/`console::read_byte` directamente). Eso impide reutilizar
la lógica desde una GUI y hace el comportamiento no testeable en host. Se extrae
un **núcleo agnóstico de UI** con tres *seams* inyectables.

### A.2 Reparto de crates

Tres capas: **lógica** (`libneocfg`), **toolkit de UI genérico** (`libneotui`,
no específico de neocfg) y **binario** de glue. La UI no vive dentro de `neocfg`.

```text
libneocfg/                     (LÓGICA de configuración; no_std target / std tests)
  src/lib.rs
  src/model.rs                 View / Intent / MenuOption / Field ...  (datos puros)
  src/ui.rs                    trait CfgUi      ← seam de presentación
  src/platform.rs              trait CfgPlatform ← seam de datos/efectos
  src/i18n.rs                  trait Translator  ← seam de traducción
  src/module.rs                CfgModule / ModuleSession / Transition
  src/app.rs                   App: bucle de navegación agnóstico de UI
  src/registry.rs              MODULES (registro de módulos)
  src/i18n_keys.rs             constantes de claves i18n
  src/modules/{system,power,locale,keyboard,about}.rs
  tests/                       MockUi / MockPlatform / MockTranslator

libneotui/                     (TOOLKIT TUI genérico y reusable; no conoce neocfg)
  src/lib.rs                   API de alto nivel (menu/list/dialog/input/progress)
  src/keys.rs                  decodificación de teclas → Key/acción
  src/widgets/{menu,list,dialog,input,progress}.rs
  src/screen.rs                cursor, limpiar, marcos, color opcional
  # lo usa neocfg y cualquier otra herramienta de consola (.NXE)

userbin/neocfg/                (binario: glue = CfgUi + CfgPlatform + Translator)
  src/main.rs                  _start → App::run(...)
  src/tui.rs                   impl CfgUi sobre libneotui
  src/neodos_platform.rs       impl CfgPlatform sobre libneodos::syscall
  src/neodos_i18n.rs           impl Translator sobre libneodos::i18n
  Cargo.toml                   deps: libneodos, libneocfg, libneotui

# FUTURO (GUI): mismo libneocfg, otro backend CfgUi. Sin nombres tipo "neocfggui".
libneogui/                     toolkit gráfico genérico (ventanas/widgets)
<binario GUI>                  front-end de libneocfg usando libneogui
```

Reglas:

- **`libneocfg` no conoce terminal, ni `libneodos`, ni colores**: solo los *seams*.
- **`libneotui` es genérico y reusable**: no importa `libneocfg`; cualquier `.NXE` de consola puede usarlo.
- Cambiar de UI = implementar `CfgUi`; **cero cambios en `libneocfg`** y cero en `libneotui`.

#### A.2.1 Reutilización real de `libneotui`

`libneotui` es un **framework de UI de consola para NeoDOS**, no un helper privado
de neocfg. Requisitos de diseño:

- **API pública estable y autocontenida**: construir una pantalla y obtener una
  acción no requiere conocer neocfg ni nada del kernel. Todo el I/O pasa por el
  trait `libneotui::Console` (`write_str` / `read_byte` / `try_read_byte` /
  `clear`); el binario aporta un backend sobre `libneodos::console`, y los tests
  aportan un mock. **Dependencia prohibida**: `libneocfg`, Ob, el Registry o
  cualquier app (y, para poder testear en host, tampoco `libneodos` directo).
- **Modelo propio**: `Screen`/`Widget`/`Key`/`Action` de `libneotui` son suyos; el
  `View`/`Intent` de `libneocfg` es otro nivel (adapta uno a otro en el binario).
- **Consumidores previstos**: `neocfg` hoy; y en el futuro cualquier herramienta
  de consola con menús/diálogos (p. ej. instaladores, asistentes, `neotop`-style
  paneles). Debe poder usarse en un `.NXE` nuevo **sin** incluir `libneocfg`.
- **Prueba de reutilización obligatoria**: un test/ejemplo que renderice un menú
  y un diálogo con `libneotui` **sin** `libneocfg` (host-testable con un `io` mock).
- **Sin estado global**: cada uso crea su propia instancia/backend; nada de
  `static mut` ni de asumir una sola pantalla.

Así, "cambiar de UI" significa: `libneotui` (consola) o `libneogui` (gráfica)
detrás del mismo `CfgUi`; y "otra app" significa reutilizar `libneotui` sin
tocar neocfg.

### A.3 Modelo de vista (datos puros, sin formatear)

Los módulos construyen **datos**, no imprimen. Los textos son **claves i18n**.

```rust
/// Una pantalla renderizable. Datos puros.
pub enum View {
    Menu { title_key, items: Vec<MenuItem>, selected: usize },
    Detail { title_key, fields: Vec<Field>, footer_key },
    Confirm { title_key, prompt_key, default_yes: bool },
    Input { title_key, prompt_key, buf: String, mask: bool },
    Message { title_key, body_keys: Vec<&'static str> },
}

pub struct MenuItem { pub label_key: &'static str, pub enabled: bool }
pub struct Field    { pub label_key: &'static str, pub value: FieldValue }
pub enum FieldValue { Text(String), KeyAndArgs(&'static str, String), Count(u64) }

/// Intención producida por la UI (entrada normalizada).
pub enum Intent {
    Select(usize), Activate, Back, Quit,
    Up, Down, PageUp, PageDown, Next, Prev,
    Char(char), Text(String), Tick,
}
```

### A.4 Seams

> **Implementación (nota).** El runtime i18n ya implementado en NeoDOS usa
> **IDs numéricos** (`libneodos::i18n::i18n_get_id(u32)` + `tr_id!`), no claves
> string. El seam `Translator` se adapta a ese modelo: los módulos emiten
> `u32` y la UI los resuelve. Los catálogos viven en
> `userbin/neocfg/locale/{en-US,es-ES,ca-ES}.toml` (compilados a `target/nlt/<lang>/neocfg.nlt` con `nltc`/NeoDev)
> y las constantes se espejan en `libneocfg/src/i18n_keys.rs`.

```rust
/// Presentación: renderiza una `View` y devuelve la `Intent` del usuario.
/// Contempla `Tick` no bloqueante para progreso/animación.
pub trait CfgUi {
    fn present(&mut self, view: &View) -> Intent;
    fn tick(&mut self) {}
}

/// Traducción: resuelve un id i18n numérico. La TUI usa libneodos; los tests,
/// identidad. Los módulos nunca formatean: emiten ids.
pub trait Translator { fn tr(&self, id: u32) -> &str; }

/// Datos/efectos: TODO el acceso al sistema pasa por aquí.
/// Devuelve `None` en las capacidades opcionales aún no implementadas (Power/Locale).
pub trait CfgPlatform {
    fn version(&self) -> Result<VersionInfo, CfgError>;
    fn about(&self) -> Result<AboutInfo, CfgError>;   // identidad/versiones (About)
    fn memory(&self) -> Result<MemInfo, CfgError>;
    fn cpu(&self) -> Result<CpuInfo, CfgError>;
    fn drives(&self) -> Result<Vec<DriveInfo>, CfgError>;
    fn process_count(&self) -> Result<u32, CfgError>;
    fn services(&self) -> Result<Vec<ServiceInfo>, CfgError>;
    fn keyboard_layout(&self) -> Result<u8, CfgError>;
    fn set_keyboard_layout(&self, layout: u8) -> Result<(), CfgError>;
    fn power(&self) -> Option<&dyn PowerOps>;    // None si no existe Power Manager
    fn locale(&self) -> Option<&dyn LocaleOps>;  // None si no existe i18n runtime
}
```

Los tipos de datos (`VersionInfo`, `MemInfo`, `CpuInfo`, `DriveInfo`,
`ServiceInfo`) viven en `libneocfg` (puros); la UI target los rellena desde
`libneodos` y la GUI hará lo mismo (o desde el mismo `CfgPlatform`).

### A.5 Módulos (lógica UI-agnóstica)

```rust
pub trait CfgModule {
    fn id(&self) -> ModuleId;
    fn title_key(&self) -> &'static str;
    fn description_key(&self) -> &'static str;
    /// Crea la sesión (estado) al entrar en el módulo.
    fn create(&self) -> Box<dyn ModuleSession>;
}

pub trait ModuleSession {
    fn view(&self, env: &dyn CfgPlatform) -> View;
    /// Reduce una intención. `Stay` = repintar, `Back` = salir del módulo,
    /// `Exit` = salir de NeoCfg.
    fn update(&mut self, env: &dyn CfgPlatform, intent: Intent) -> Transition;
}

pub enum Transition { Stay, Back, Exit }
```

`Power`/`Locale` usan `env.power()`/`env.locale()`; si son `None`, la sesión
devuelve una `View::Message` con la clave `*.not_available`. Cuando esos
subsistemas existan, **solo cambia la implementación de `CfgPlatform`**, no la
lógica del módulo.

### A.6 Bucle de aplicación (único para todas las UIs)

```rust
pub struct App<'a> {
    modules: &'a [&'a dyn CfgModule],
    translator: &'a dyn Translator,
    ui: &'a mut dyn CfgUi,
}

impl App<'_> {
    pub fn run(&mut self, env: &dyn CfgPlatform) -> Result<(), CfgError> {
        loop {
            let view = self.main_menu_view();
            match self.ui.present(&view) {
                Intent::Quit => return Ok(()),
                Intent::Select(i) | Intent::Activate if i < self.modules.len() => {
                    if self.run_module(self.modules[i], env)? == Transition::Exit {
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
    }
    fn run_module(&mut self, m: &dyn CfgModule, env: &dyn CfgPlatform)
        -> Result<Transition, CfgError>
    { /* view → present → update hasta Back/Exit */ }
}
```

Tanto `userbin/neocfg` (TUI) como `userbin/neocfggui` (futuro) se reducen a:
`App::run(&TerminalUi::new(), &NeodosPlatform::new())`.

### A.7 i18n y errores

- Los módulos **nunca** formatean: emiten claves; la UI resuelve con `Translator`.
- `CfgError { ModuleUnavailable, PermissionDenied, Io(i64), Cancelled }`; la UI
  decide cómo mostrarlo (mensaje en TUI, diálogo en GUI).

### A.8 Testabilidad en host

`libneocfg` es `#![cfg_attr(not(test), no_std)]` (patrón de `libnet-config`):
los tests corren en host con `MockPlatform` + `MockTranslator` + `MockUi`
(que devuelve una secuencia de `Intent` y captura las `View`). Con eso se
verifican sin kernel: navegación, read-only de System, cambio de layout de
Keyboard, planes de Power y fallback de Locale cuando falta su subsistema, y
todos los textos vía claves.

### A.9 Wiring

| Elemento | Cambio |
| --- | --- |
| `libneocfg/` | **NUEVO** crate de lógica (raíz del repo, como `libnet`). |
| `libneotui/` | **NUEVO** toolkit TUI **reusable** (raíz del repo); sin deps, I/O vía su trait `Console`. |
| `userbin/neocfg/` | Binario glue; deps `libneodos` + `libneocfg` + `libneotui`. |
| `neodev/src/image.rs` | Añadir `'neocfg'` a la lista de binarios (igual que `netcfg`). |
| `libneogui/` + binario GUI | Futuro: nueva UI, **sin tocar `libneocfg` ni `libneotui`**. |
| `docs/userland/shell.md` | Añadir `neocfg`. |

### A.10 Criterios de aceptación añadidos a #322

- [ ] `libneocfg` compila y sus tests host pasan con `MockUi`/`MockPlatform`.
- [ ] `userbin/neocfg` no contiene lógica de módulos: solo `CfgUi`/`CfgPlatform`/`Translator`.
- [ ] `CfgModule`/`ModuleSession` no importan nada de terminal ni de `libneodos`.
- [ ] Añadir una segunda UI (o un test) no requiere cambios en `libneocfg`.
- [ ] `libneotui` compila y se usa en un test/ejemplo **sin** `libneocfg` (reutilización probada).
- [ ] `libneotui` no depende de `libneocfg`, Ob, Registry ni de ninguna app.
- [ ] `libneotui` no usa estado global (cada uso instancia su backend).

---

*Este documento constituye la especificación de diseño de NeoCfg v0.1.*
*No se implementará código hasta la aprobación del ARB.*
*Las dependencias externas (Power Manager, i18n runtime) se trackean en `roadmap/improvements.md`.*
