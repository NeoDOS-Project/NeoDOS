# i18n.nxl — Servicio centralizado de internacionalización

> **Versión:** v0.2-reviewed
> **Estado:** Revisado y aprobado para implementación por fases (#882–#888).
> El diseño no modifica código, kernel, syscalls ni configuración de producción
> por sí mismo.
> **Fecha de auditoría:** 2026-12-03
> **Base auditada:** `develop` @ `5ec88d7` (v0.55.0)
> **Rama del documento:** `docs/i18n-nxl-design`
> **Issue:** #848
> **Relacionados:** #92 (locale por usuario), #326 (NeoCfg Power/Locale),
> #327 (wrappers de lectura de libneodos), #576–#583 (endurecimiento NLT),
> #580 (negociación de locale), #582 (firmas NLT), #357 (timezone/DST),
> #467 (reloj monotónico), #411/#105 (paquetes/instalación),
> `docs/design/timezone-local-time-design.md`,
> `docs/design/system-configuration-time-network-security-update-design.md`,
> `docs/design/neocfg-design.md`, `docs/userland/nlt.md`
> **Impacto ABI:** nueva NXL con tabla de exportación versionada. No requiere
> syscalls nuevas. Depende de políticas del Registry (ACL) para las escrituras
> de preferencias, no de una ABI nueva.

---

## 0. Resumen de decisiones

1. **`i18n.nxl` es un motor sin estado**, no un servicio con caché global. La
   región NXL se comparte entre todos los procesos y no existe aislamiento de
   memoria por proceso; guardar estado mutable dentro de la NXL lo convertiría
   en estado compartido entre usuarios y aplicaciones. Todo el estado
   (catálogos, buffers, contexto) vive en el proceso llamante.
2. **La carga de ficheros y la caché por proceso viven en `libi18n`**, una
   biblioteca estática fina que usa `libneodos` para syscalls, VFS, Registry y
   recursos. `i18n.nxl` solo valida, consulta y formatea.
3. **Se reutiliza NLTv3** como contenedor de mensajes. Los datos regionales y
   las reglas de plural se añaden como un **perfil de locale** dentro del mismo
   contenedor, con un bloque regional v2 (TLV). No se crea un formato binario
   nuevo en la fase 1.
4. **Las reglas de pluralización se cargan como datos CLDR**, no como `match`
   hardcodeado. El motor actual es incorrecto para catalán, francés, ruso,
   polaco, checo y árabe en casos documentados (ver §1.4).
5. **Idioma y formato regional se separan**: `Language` (interfaz) y `Format`
   (números/fechas/moneda). Una aplicación puede mostrar la interfaz en catalán
   y formatear fechas en español.
6. **La NXL no es propietaria de la configuración**: las preferencias siguen en
   el Registry. `i18n.nxl` no escribe; `libi18n` valida y escribe a través de
   Cm, y el kernel aplica permisos.
7. **Requisitos previos explícitos** antes de implementar partes del diseño:
   ACL del Registry para `\Control\Locale` (admin) y para los hives de usuario;
   montaje de `\Registry\User\<SID>`; `libtimezone` para conversión local. Sin
   ellos, el diseño sigue siendo válido pero algunas fases quedan bloqueadas.

---

## 1. Auditoría del estado actual

### 1.1 Método

Se han leído el código, los documentos y las herramientas reales del
repositorio, y se ha contrastado cada afirmación con al menos una fuente
ejecutable o un fichero de datos. No se ha ejecutado ningún build ni test
(regla permanente del repositorio). Las rutas y números de línea citados
corresponden al commit auditado.

PRs relacionados consultados: #405 (NLTv3 completo), #596 (endurecimiento
i18n #572–#583), #627 (reducción del pool estático, #576), #784 (NeoCfg
Certificados), #595 (scaffold de NeoCfg). Issues abiertas relevantes: #92
(locale por usuario), #326 (NeoCfg Power/Locale), #582 (firmas NLT en release),
\#30 (NeoCfg).

### 1.2 Cargador NXL

| Hecho | Evidencia |
| --- | --- |
| Región NXL: `0x1e00_0000..0x1e20_0000` (2 MiB) | `neodos-kernel/src/syscall/nxl.rs:13-16` |
| 8 slots de 256 KiB | `nxl.rs:15-19`, `docs/architecture/overview.md:499` |
| Tamaño máximo de una NXL: un slot (256 KiB); se rechaza si es mayor | `nxl.rs:17-19`, `nxl.rs:181-185` |
| Solo `fs.nxl` se carga en boot | `nxl.rs:95-113` |
| El resto se carga bajo demanda con `sys_loadlib` (RAX 25) | `libneodos/src/syscall/process.rs:77-81`, `neodos-kernel/src/syscall/handlers.rs:466-486` |
| Modelos legacy (`ET_EXEC`, base fija) y PIE (`ET_DYN`, cualquier slot) | `nxl.rs:162-297`, `nxl.rs:561-658` |
| La tabla de exportación empieza por `version: u32`; el cargador solo rechaza `version == 0` | `nxl.rs:116-119`, `nxl.rs:268-276`, `nxl.rs:633-643` |
| No hay negociación de versión (major/minor), ni versionado de símbolos | `nxl.rs:268-276`; no existe API de unload/refcount |
| No hay `unload`: un slot ocupado queda ocupado hasta reiniciar | no existe función de descarga en `nxl.rs` |
| Resolución de imports PIE por nombre; un import no resuelto solo avisa | `nxl.rs:495-559` |
| Una sola CR3 para todo el sistema; la ventana de usuario y la región NXL están mapeadas globalmente | `docs/memory/memory.md:100-110`; `paging.rs:414-495`; no hay CR3 por proceso |
| Los segmentos con `PF_W` de una NXL se marcan `USER_ACCESSIBLE + WRITABLE` | `nxl.rs:752-779` |

**Consecuencia crítica:** el `.data`/`.bss` de una NXL es memoria compartida
por todos los procesos. Cualquier proceso Ring 3 puede escribirla (y, en el
modelo actual de una sola CR3, leer/escribir la ventana de usuario de otro
proceso). `libconsole-nxl` ya mantiene historial en `static mut`
(`libconsole-nxl/src/history.rs:17-25`), lo que ilustra el patrón: ese estado
es global, no por proceso. La nueva NXL no puede repetir ese diseño.

**Presupuesto de slots:** con `fs.nxl`, `math.nxl`, `console.nxl` y `net.nxl`
desplegadas (`neodev/src/image.rs:691-694`), `i18n.nxl` sería la quinta; quedan
tres slots. Es suficiente para esta NXL, pero no para un modelo de “un NXL por
idioma” ni para recarga dinámica.

### 1.3 `libneodos`

| Hecho | Evidencia |
| --- | --- |
| Runtime i18n completo en Ring 3 | `libneodos/src/i18n.rs` (1010 líneas) |
| Pool estático: 8 tablas × 8 KiB, más 3 buffers de 8 KiB | `i18n.rs:19-31`, `i18n.rs:95-111` |
| Huella estática aproximada: 11 × 8 KiB ≈ 88 KiB por binario | cálculo sobre `i18n.rs:95-107` |
| Idioma activo: `MAX_LANG = 16`; app: `MAX_APP_NAME = 32` | `i18n.rs:31-32` |
| Locale del sistema: `\Registry\Machine\System\CurrentControlSet\Control\Locale\Language` | `i18n.rs:73-76` |
| Ruta de catálogo: `C:\NeoDOS\System\Globalization\<locale>\<app>.nlt` | `i18n.rs:265-286` |
| Cadena de fallback: exacta → idioma → canónico → `en-US` (máx. 4) | `i18n.rs:353-358`, `libnlt/src/lang.rs:179-207` |
| Búsqueda de mensaje: recorre **todas** las tablas cargadas y devuelve el primer `id` coincidente | `i18n.rs:360-374` |
| IDs por app empiezan en 1001 y se repiten entre apps | `tools/nltc/src/main.rs` (`auto_id = 1001`); `userbin/*/locale/*.toml` |
| `i18n_get_id` devuelve `#<id>` como marcador de ausencia | `i18n.rs:376-437` |
| Formateo regional: entero, moneda, fecha, hora | `i18n.rs:611-678` |
| `i18n_region()` devuelve el bloque de la **primera** tabla cargada que tenga uno | `i18n.rs:475-485` |
| Enumeración de locales: escanea la raíz, máx. 32, sin ordenar ni validar | `i18n.rs:821-941` |
| `i18n_init()` solo se ejecuta una vez; no hay recarga de preferencias de usuario | `i18n.rs:291-314` |
| `i18n_set_language()` solo cambia la etiqueta; no recarga tablas | `i18n.rs:713-716` |
| No hay API por locale explícito: el locale es estado global del proceso | todo `i18n.rs` |
| `i18n_load_from_package()` usa `C:\NeoDOS\System\<app>\resources\...` | `libneodos/src/res.rs:5-25`, `i18n.rs:780-819` |
| Firmas NLT: features `i18n-signatures` / `i18n-require-signed`, desactivadas por defecto | `libneodos/Cargo.toml:16-21` |

**Colisión de IDs:** como cada app numera desde 1001 y `i18n_try_get_id`
recorre todas las tablas, cargar dos catálogos de apps distintas puede devolver
el mensaje de la app equivocada. Hoy no se manifiesta porque cada proceso carga
normalmente un solo catálogo; un servicio centralizado que sirva mensajes de
varias apps no puede heredar esta semántica.

### 1.4 `libnlt` y el formato NLT

| Hecho | Evidencia |
| --- | --- |
| NLTv2 (legacy) y NLTv3 (actual), parser sin asignación | `libnlt/src/lib.rs:1-31` |
| Índice ordenado, búsqueda binaria O(log n) | `libnlt/src/lib.rs:284-306` |
| Compresión LZSS opcional, UTF-16LE opcional, CRC32 del payload | `libnlt/src/lib.rs:58-84`, `libnlt/src/lzss.rs` |
| Firmas Ed25519 opcionales; cubren todo antes de la firma | `docs/userland/nlt.md:61-98` |
| Grupos plurales: 6 categorías fijas `zero/one/two/few/many/other` | `libnlt/src/plural.rs:1-16` |
| Reglas de plural **hardcodeadas por `language_id`** | `libnlt/src/plural.rs:18-68` |
| Bloque regional v1: 6 cadenas + 3 flags | `libnlt/src/region.rs:1-66` |
| Formateo de patrones sin soporte de texto entrecomillado | `libnlt/src/region.rs:234-333` |
| Formateo de números: agrupación fija de 3, solo enteros | `libnlt/src/region.rs:119-152` |
| Moneda: decimales siempre 2 en la API de `libneodos` | `libneodos/src/i18n.rs:628-642` |
| No hay porcentajes, unidades, nombres de mes/día, era ni calendario | ausencia en `region.rs` |
| `MAX_TABLE_SIZE = 16384`, pero el runtime usa `MAX_FILE = 4096` | `libnlt/src/lib.rs:84`, `i18n.rs:34` |

**Errores verificables de las reglas actuales** (contrastadas con CLDR):

- **Catalán**: CLDR tiene categoría `many` para millones (`1.000.000 de dies`);
  `plural.rs` solo devuelve `one`/`other` (caso por defecto).
- **Francés**: CLDR tiene `many` para millones y `one` para `i = 0,1` con
  decimales; `plural.rs` solo distingue `n == 0 || n == 1`.
- **Ruso**: CLDR usa `v = 0` y operandos `i`, no `n`; con decimales el resultado
  actual es incorrecto.
- **Polaco**: CLDR no comparte la regla rusa; `21` es `many`, pero el código
  actual lo clasifica como `one` al agrupar `14 | 17 | 24`.
- **Checo**: CLDR usa `i = 1 and v = 0`, `i = 2..4 and v = 0`, `v != 0` como
  `many`; el código actual lo agrupa con ruso/polaco.
- **Árabe**: CLDR devuelve `other` para `100..102`; el código actual devuelve
  `many` para todo lo que no entra en los casos anteriores.

También falta el **plural ordinal** (CLDR lo define por separado; por ejemplo,
inglés `1st/2nd/3rd/4th`). No es imprescindible para la v1, pero el modelo de
datos no debe impedirlo.

### 1.5 Recursos regionales existentes

| Hecho | Evidencia |
| --- | --- |
| Locales desplegados: `ca-ES`, `en-US`, `es-ES` | `userbin/*/locale/`, `tools/neolocale/locale/` |
| 62 catálogos NLT por locale compilados a `target/nlt/<lang>/` | `ls target/nlt/en-US/*.nlt` |
| Mayor NLT desplegado: `neocfg.nlt`, 1374 bytes | `find ... -printf '%s'` |
| **Ningún `[region]` desplegado**: 0 ficheros | `grep -rl '\[region\]' userbin/*/locale tools/*/locale` |
| El compilador soporta `[region]`, pero no hay datos | `tools/nltc/src/main.rs` |
| `datetime` no usa `i18n_format_date/time`; usa `libntp::format_date/time` | `userbin/datetime/src/main.rs:56-78` |
| `nxlocale region` muestra “no hay formatos regionales cargados” | `userbin/nxlocale/src/main.rs:141-160` |

Por tanto, las funciones `i18n_format_date`/`i18n_format_time` existen y están
probadas a nivel de `libnlt`, pero **no se usan en producción** y no hay datos
regionales reales. El diseño no puede asumir que el motor regional está
“terminado”.

### 1.6 `libneocfg` y NeoCfg

| Hecho | Evidencia |
| --- | --- |
| Núcleo UI-agnóstico con `CfgPlatform`, `CfgModule`, `Translator` | `libneocfg/src/platform.rs`, `libneocfg/src/module.rs` |
| `LocaleOps`: `active_locale`, `available_locales`, `set_locale` | `libneocfg/src/platform.rs:121-126` |
| El módulo Locale es un stub que muestra “pending” | `libneocfg/src/modules/locale.rs` |
| `neocfg` escribe `\Control\Locale\Language` directamente con Cm | `userbin/neocfg/src/neodos_platform.rs:334-357` |
| No hay preferencia por usuario ni por aplicación | ausencia en `LocaleOps` |

NeoCfg ya tiene el seam correcto para consumir un servicio centralizado, pero su
implementación actual duplica la escritura del Registry y no distingue ámbitos.

### 1.7 Registry y persistencia

| Hecho | Evidencia |
| --- | --- |
| Hives montados en boot: `SYSTEM` y `SOFTWARE` | `neodos-kernel/src/cm/init.rs:1-60` |
| `\Registry\User` se crea como directorio, pero **no se monta ningún hive** | `cm/init.rs:20-25` |
| Máximo 8 hives montados | `cm/manager.rs:9`, `cm/manager.rs:34` |
| Máximo 2048 celdas por hive; valores inline de 4096 bytes | `cm/hive/types.rs:5`; `docs/registry/registry.md` |
| La autorización Cm solo protege el subárbol de confianza (`Software\NeoDOS\Trust`) | `cm/security.rs:1-86` |
| El resto de claves, incluida `\Control\Locale`, no tiene ACL | `cm/security.rs:70-77` |
| `Language` se siembra a `en-US` en boot | `cm/init.rs:116-134` |
| `TimeZoneInformation` se siembra con offset 0 y DST off | `cm/init.rs:157-180` |
| `cm_load_hive` es admin y carga `C:\System\Registry\<name>.hiv` (canonicalizado) | `cm/api.rs:31-79`; `paths.rs:72` |

**Consecuencia de seguridad:** cualquier proceso Ring 3 puede abrir
`\Control\Locale` y escribir `Language`; no hay comprobación de administrador.
Esto es aceptable para un prototipo, pero incompatible con un servicio de
preferencias centralizado y multiusuario. El diseño debe corregirlo en Cm (sin
syscall nueva) antes de declarar que las preferencias globales están protegidas.

### 1.8 Usuarios, sesiones y SID

| Hecho | Evidencia |
| --- | --- |
| SAM, SID, token, ACL y `SeAccessCheck` implementados | `docs/design/users-security-design.md:1-40` |
| `ObTokenInfo` expone SID, grupos, admin, integridad y `session_id` | `libneodos/src/syscall/ob.rs:255-267` |
| `ObSessionInfo` expone SID y nombre de usuario | `ob.rs:269-282` |
| Logon/logoff/lock/unlock vía `ObSetInfoClass` | `ob.rs:176-183`, `ob.rs:529-574` |
| Perfiles en disco y registro en `\Registry\Machine\Software\NeoDOS\Profiles` | `cm/profile.rs`, `users-security-design.md:449-475` |
| Hive por usuario `\Registry\User\{sid}`: **diseñado, no montado** | `users-security-design.md:449-456`; `cm/init.rs:20-25` |
| #92 sigue abierto: locale por usuario en `\Registry\User\<SID>\Control Panel\International\Locale` | `gh issue view 92` |

Hay identidad suficiente para decidir “mi SID” y “mi sesión”, pero no hay
almacén por usuario operativo. Es un prerrequisito, no un detalle.

### 1.9 Timezone / hora local

| Hecho | Evidencia |
| --- | --- |
| El RTC es UTC autoritativo | `docs/design/timezone-local-time-design.md:45-60` |
| El kernel deriva hora local con offset fijo + ventana DST de mes/día | `neodos-kernel/src/cm/timezone.rs:1-60` |
| `ObInfoClass::TimeZone = 40`, `LocalDateTime = 41` | `neodos-kernel/src/syscall/ob/query/time.rs` |
| `libtimezone` implementado (TZif + subárbol Zoneinfo, actualizable por paquete) | `libtimezone/`, `packages/tzdata/Zoneinfo/` |
| Clases activas `TimeZoneInfo=64`, `TimeZone=73` (43/52 ocupadas) | `docs/design/timezone-local-time-design.md` |

`i18n.nxl` **no debe convertir UTC a local ni duplicar TZDB**. Recibirá una
fecha/hora civil ya resuelta (o un `LocalDateTime`) y, como máximo, formateará
el offset o el identificador de zona como texto. La precisión DST es
responsabilidad de `libtimezone` cuando exista.

### 1.10 Herramientas

| Herramienta | Estado | Uso |
| --- | --- | --- |
| `tools/nltc` | Implementada | Compila TOML → NLTv3; genera IDs, keymap, Rust |
| `tools/neolocale` | Implementada (host) | Valida, stats, diff, coverage, crea TOML |
| `userbin/nxlocale` | Implementada (Ring 3) | `list`, `current`, `region`, `set` |
| `userbin/neocfg` | Implementada (TUI) | Módulo Locale en stub |
| `scripts/check-i18n.sh` | Implementado | Cobertura, IDs congelados, bindings, keymap |
| `userbin/who` | Implementada | Lista sesiones y SID |

No hay `neoreg` ni instalador de paquetes en runtime. `neoget`/`libneopkg` son
diseño (`docs/userland/packages.md`); `libupdate`/`neoupdate` también
(`docs/design/libupdate-neoupdate-design.md`).

### 1.11 Contradicciones documentación ↔ código

| Documento dice | Código real | Impacto |
| --- | --- | --- |
| `C:\System\Locale\...` (`docs/userland/nlt.md:247-260`) | `C:\NeoDOS\System\Globalization\...` (`i18n.rs:266`) | Los instaladores y la documentación apuntan a rutas distintas |
| `libmath`/`libarith` se cargan en boot (`docs/architecture/overview.md:508-511`) | Solo `fs.nxl` se carga en boot (`nxl.rs:95-113`) | El estado real de slots es menor, pero la documentación confunde |
| Recursos en `C:\Programs\<app>\resources` (`docs/userland/nxe-ecosystem.md:244`) | `C:\NeoDOS\System\<app>\resources` (`res.rs:5`) | `i18n_load_from_package` y los empaquetadores deben usar la ruta real |
| Un directorio por locale (`docs/userland/nlt.md:247-254`) | `neodev` reparte los NLT entre `<locale>` y `<lang>` por el límite de hojas NE2 (`neodev/src/image.rs:735-790`) | Un pack de idioma debe instalarse en dos directorios o el runtime debe enumerar ambos |
| “Regional formats Done” (`docs/userland/nlt.md:376`) | 0 bloques `[region]` desplegados; `datetime` no los usa | La funcionalidad existe pero no está integrada |
| “Per-user locale pending” (`nlt.md:379`) | Correcto: #92 abierto y hive de usuario no montado | El diseño debe tratarlo como fase bloqueada |

Estas discrepancias no son cosméticas: afectan a la distribución, a la
instalación y a las pruebas de aceptación.

### 1.12 Inventario: reutilizar, adaptar, desarrollar

**Reutilizar tal cual**:

- Formato NLTv3 y `libnlt` (parser, CRC32, LZSS, UTF-16, Ed25519 opcional).
- `nltc`, `neolocale`, `check-i18n.sh` y el modelo de keymap compile-time.
- Cm/Registry como fuente de verdad; `libneodos::registry::RegistryKey`.
- VFS, `res` y el namespace de recursos.
- SAM/SID/token/sesiones para el ámbito de usuario.
- `libneocfg` como cliente de UI.

**Adaptar**:

- `libneodos::i18n`: convertir en fachada de compatibilidad sobre `libi18n`;
  eliminar la búsqueda global por ID y el estado estático compartido.
- `libnlt::region`: añadir bloque v2 (TLV), patrones con comillas, nombres de
  mes/día, porcentajes y unidades.
- `libnlt::plural`: sustituir el `match` por reglas de datos; conservar la API
  de selección.
- `nltc`: emitir perfiles de locale, reglas de plural y validar IDs reservados.
- `neocfg`/`nxlocale`: distinguir sistema/usuario/app y mostrar errores reales.
- `neodev`/imagen: empaquetar perfiles y manejar el reparto `<locale>/<lang>`.

**Desarrollar**:

- `libi18n-abi` (tipos `#[repr(C)]` compartidos).
- `libi18n-nxl` (`i18n.nxl`): motor sin estado.
- `libi18n` (cliente estático): carga, caché por proceso, preferencias, API Rust.
- Perfil de locale y datos CLDR derivados.
- Herramienta de validación/instalación de packs y manifiesto.
- Pruebas de ABI, corrupción, concurrencia y presupuesto de memoria.

---

## 2. Justificación de la nueva NXL

### 2.1 Problemas que resuelve

1. **Duplicación de código y reglas.** Hoy cada binario enlaza `libneodos` y
   lleva su propio runtime i18n (~88 KiB de `.bss`). Las reglas lingüísticas se
   copian en cada app y no hay una única implementación verificada.
2. **Reglas incorrectas.** La pluralización hardcodeada no cubre CLDR; los
   formatos regionales no se despliegan. Un servicio compartido permite
   corregir una vez y beneficiar a todas las apps.
3. **Estado global por proceso.** El locale es una variable estática del
   proceso; no hay forma limpia de pedir “formatea esto en `es-MX`” sin cambiar
   el estado global. La NXL puede ofrecer funciones con locale explícito.
4. **Caché y recursos.** Cargar todos los idiomas es inviable; hace falta una
   política de carga bajo demanda y límites. La NXL puede validar y consultar
   sin cargar nada; el cliente decide qué cargar.
5. **Distribución independiente.** Los idiomas deben poder instalarse sin
   actualizar la NXL. NLT ya lo permite; el diseño lo formaliza con perfiles y
   packs.
6. **Integración con NeoCfg y usuarios.** Un único punto de resolución evita
   que cada herramienta lea el Registry a su manera.
7. **Base para ABI estable.** Una tabla versionada permite crecer sin romper a
   las apps, algo que el runtime actual (API Rust estática) no ofrece.

### 2.2 Por qué una NXL y no solo una crate estática

Una crate estática se enlaza en cada `.NXE`: el código se duplica en disco y en
memoria, y cada corrección exige recompilar todas las apps. Una NXL se carga una
vez, se comparte entre procesos y se actualiza sin recompilar clientes. El
coste es un slot de 256 KiB y la disciplina de ABI; el beneficio es mayor cuanto
más crece el número de apps.

### 2.3 Alternativas descartadas

| Alternativa | Motivo para descartarla |
| --- | --- |
| Solo `libnlt` estático en cada app | Duplica código y reglas; no centraliza; no resuelve preferencias |
| Servicio en kernel | Añade complejidad Ring 0, syscalls y estado global; viola “no nuevas syscalls sin justificación”; los datos CLDR no pertenecen al kernel |
| ICU4X completo | Dependencia y tamaño desproporcionados; el proyecto no necesita collation, break iteration, transliteración ni todos los calendarios |
| Un NXL por idioma | Consume slots (8) y no hay unload; además el idioma es dato, no código |
| Estado global en `i18n.nxl` | La región NXL es compartida y escribible; filtrado entre usuarios y apps |
| Formato binario nuevo desde cero | NLTv3 ya es compacto, versionado y probado; solo hay que extenderlo |

---

## 3. Alcance y responsabilidades

### 3.1 Dentro del alcance

- Identificadores BCP 47 (subconjunto), canonicalización y fallback.
- Locale del sistema, por usuario y explícito por llamada.
- Mensajes por ID estable, contextos, parámetros tipados, pluralización.
- Formatos regionales: fechas, horas, números, moneda, porcentaje y un conjunto
  acotado de unidades.
- Perfil de locale y packs independientes de la NXL.
- Diagnóstico de claves ausentes y recursos incompletos.
- ABI versionada y cliente Rust de userland.
- Integración con libneodos, libneocfg, Registry, usuarios, FS y herramientas.

### 3.2 Fuera del alcance

- Convertir UTC ↔ hora local o implementar TZDB (lo hace `libtimezone`).
- Collation, ordenación lingüística, transliteración, segmentación de texto.
- Calendarios no gregorianos, eras históricas, numeración no latina (v1).
- Traducción automática, gestión de traductores o CMS.
- Motor de plantillas complejo tipo ICU MessageFormat completo.
- Firmas/actualizaciones de paquetes completas (se integra con el diseño
  existente, no se implementa aquí).
- Cambios de kernel, syscalls nuevas o modificación del cargador NXL.

### 3.3 Matriz de responsabilidades

| Responsabilidad | `i18n.nxl` | `libi18n` | `libneodos` | Registry/Cm | Kernel |
| --- | --- | --- | --- | --- | --- |
| Parsear/canonicalizar BCP 47 | Sí | No | No | No | No |
| Resolver cadena de fallback | Sí | Orquesta | No | No | No |
| Validar NLT/perfil | Sí | No | No | No | No |
| Leer ficheros de catálogo | No | Sí (VFS/res) | Wrappers | No | No |
| Cachear catálogos por proceso | No | Sí | No | No | No |
| Seleccionar plural | Sí | No | No | No | No |
| Formatear números/fechas | Sí | No | No | No | No |
| Leer/escribir preferencias | No | Sí | Wrappers | Persistencia/ACL | Aplica ACL |
| Convertir UTC ↔ local | No | No | No | No | `libtimezone` futuro |
| Ciclo de vida NXL | No | `loadlib` | `sys_loadlib` | Ruta `Library\i18n` | Cargador |

---

## 4. Arquitectura general

### 4.1 Capas

```text
┌──────────────────────────────────────────────────────────────┐
│ Aplicaciones Ring 3 (.NXE)                                   │
│  neoshell · nxlocale · neocfg · datetime · ...               │
└───────────────┬──────────────────────────────────────────────┘
                │ API Rust segura
┌───────────────▼──────────────────────────────────────────────┐
│ libi18n (estática, por proceso)                               │
│  · carga perezosa de i18n.nxl                                 │
│  · contexto y caché de catálogos (límites)                    │
│  · lectura/validación/escritura de preferencias               │
│  · resolución de rutas y lectura de ficheros                  │
│  · API Rust: Locale, Catalog, MessageArgs, FormatOptions      │
└───────┬───────────────────────────────┬──────────────────────┘
        │ ABI C versionada              │ syscalls (libneodos)
┌───────▼───────────────────────┐   ┌───▼──────────────────────┐
│ i18n.nxl (motor sin estado)   │   │ libneodos                │
│  · BCP 47                     │   │  ob_open/read, cm_*,     │
│  · NLT/perfil                 │   │  res_*, token, loadlib   │
│  · plural (reglas CLDR)       │   └───┬──────────────────────┘
│  · formatos regionales        │       │
│  · sin .data/.bss mutable     │   ┌───▼──────────────────────┐
└───────────────────────────────┘   │ Kernel: Ob, Cm, VFS,     │
                                    │ Token/ACL, scheduler     │
                                    └──────────────────────────┘

           ┌──────────────────────────────────────────┐
           │ libtimezone (futuro)                     │
           │  UTC ↔ local, TZif, ambigüedad DST       │
           └──────────────────────────────────────────┘
                 ▲
                 │ fecha/hora civil ya resuelta
           libi18n / apps → i18n.nxl (solo formato)
```

### 4.2 Decisión: motor sin estado

`i18n.nxl` **no tendrá variables estáticas mutables, ni `.data`, ni `.bss` con
estado**. Todo lo que necesita una llamada se pasa por parámetro:

- bytes del catálogo y su longitud;
- un descriptor `I18nCatalog` en memoria del llamante;
- buffers de salida del llamante;
- locale y opciones explícitas.

Motivos:

1. La región NXL es compartida y escribible por cualquier proceso; un `static
   mut` sería un canal de fuga entre usuarios.
2. No hay `unload` ni refcount; un estado global no se puede limpiar.
3. La concurrencia entre procesos y threads no tiene un mutex de userland
   seguro (un spinlock puede quedar bloqueado si el holder es desalojado).
4. Un motor puro es trivial de probar en host y de razonar.

La consecuencia es que `libi18n` es quien cachea. Es una decisión deliberada:
**la NXL comparte código, no datos**.

### 4.3 Componentes

| Componente | Tipo | Responsabilidad |
| --- | --- | --- |
| `libi18n-abi` | crate `no_std` | Tipos `#[repr(C)]`, constantes de versión/estado, asserts de layout |
| `libi18n-nxl` | `.NXL` PIE | Implementación del motor y tabla de exportación |
| `libi18n` | crate estática | Cliente Rust, contexto, caché, preferencias, rutas, errores |
| Perfil de locale | recurso `.nlt` | Datos regionales, reglas de plural, nombres de calendario |
| Catálogos de app | recurso `.nlt` | Mensajes por dominio |
| `nltc` | host | Compila TOML → NLT; valida perfiles y reglas |
| `neolocale` | host | Valida/inspecciona/diff/coverage |
| `nxlocale` | Ring 3 | Lista, consulta, cambia preferencias |
| `neocfg` | Ring 3 | UI de configuración |

### 4.4 Flujos

**Carga de un catálogo**:

```text
app → libi18n::Context::tr(key)
  → resuelve locale (explícito > app > usuario > sistema)
  → calcula cadena de fallback
  → busca en caché por (dominio, locale)
  → si falta: res.opens/read() del .nlt a un buffer del contexto
  → i18n.nxl::catalog_open(bytes, len, expected_domain, &mut catalog)
      → valida header, CRC, índice, límites, locale
  → i18n.nxl::catalog_get(&catalog, id, out, cap)
  → devuelve &str o marcador + estado
```

**Formateo**:

```text
app → libi18n::format_date(locale, date, opts)
  → carga el perfil de locale (una vez por contexto)
  → i18n.nxl::format_date(&profile, date, opts, out, cap)
  → devuelve longitud o BufferTooSmall
```

**Cambio de preferencia**:

```text
app/herramienta → libi18n::set_preference(scope, tag)
  → i18n_tag_parse(tag) (validación en la NXL)
  → abre la clave Cm del ámbito
  → escribe Language/Format
  → kernel Cm aplica ACL (admin / propietario)
  → el contexto invalida su caché de locale
```

### 4.5 Concurrencia

- `i18n.nxl`: funciones reentrantes y libres de estado; se pueden llamar desde
  varios threads y procesos a la vez.
- `libi18n::Context`: **no es `Sync`**. Cada thread debe tener su contexto, o
  el llamante debe sincronizarlo. Esto evita locks inseguros en userland.
- La caché es por proceso y por contexto; no se comparte entre apps.
- No se usa el heap de la NXL; no hay asignador compartido.

---

## 5. Diagrama de dependencias

```text
                         ┌─────────────────────┐
                         │ userbin/<app>       │
                         └──────┬──────────────┘
                                │
              ┌─────────────────┼──────────────────┐
              │                 │                  │
     ┌────────▼────────┐ ┌──────▼───────┐ ┌────────▼────────┐
     │ libi18n         │ │ libneocfg    │ │ libneodos       │
     │ (cliente)       │ │ (UI/lógica)  │ │ (syscalls)      │
     └───┬─────────┬───┘ └──────┬───────┘ └────────┬────────┘
         │         │            │                  │
         │         └────────────┘                  │
         │                                         │
┌────────▼────────┐                       ┌────────▼────────┐
│ libi18n-abi     │                       │ kernel          │
│ (tipos ABI)     │                       │ Ob/Cm/VFS/Token │
└────────┬────────┘                       └─────────────────┘
         │
┌────────▼────────┐        sys_loadlib
│ i18n.nxl        │◄────────────────────────────── libneodos
│ (motor)         │
└─────────────────┘

libtimezone (futuro) ──► apps/libi18n (fecha civil ya resuelta)
```

Reglas de dependencia:

1. El kernel **no** depende de `i18n.nxl` ni de datos CLDR.
2. `i18n.nxl` **no** depende de `libneocfg`, `libneodos`, `libtimezone` ni del
   Registro. Solo usa `libi18n-abi` y, si necesita leer ficheros, syscalls
   propias (preferiblemente ninguna; la lectura la hace `libi18n`).
3. `libi18n` depende de `libneodos`, `libi18n-abi` y `libnlt` (para tipos
   compartidos y validación host); no depende de apps.
4. `libneocfg` depende de `libi18n`, no al revés.
5. `libtimezone` no depende de `i18n.nxl`; la relación es de datos, no de
   código.
6. No hay ciclos: `app → libi18n → i18n.nxl` y `app → libneocfg → libi18n`.

---

## 6. Diseño de la API pública

### 6.1 Convenciones ABI

- `extern "C"`, `#[repr(C)]`, solo enteros de ancho fijo, punteros y arrays.
- Nada de `bool`, `enum` sin `#[repr(u32)]`, `String`, `&str`, `Result` ni
  `panic!` cruzando la frontera.
- Cadenas UTF-8 con `(ptr, len)`; no se exige NUL. Las rutas y tags pueden
  llevar NUL solo si se documenta.
- Estado de retorno `i64`: `0` = OK; negativo = error. Los `out_len` se
  escriben siempre que sea posible, incluso en error de buffer pequeño.
- La NXL nunca reserva memoria, nunca retiene punteros y nunca llama a código
  del llamante (sin callbacks).
- La tabla de exportación es version-first:

```rust
#[repr(C)]
pub struct I18nAbiTable {
    pub version: u32,      // 1
    pub struct_size: u32,  // bytes de la tabla; permite crecer al final
    pub flags: u32,        // reservado, 0
    pub reserved0: u32,
    pub tag_parse: extern "C" fn(*const u8, usize, *mut I18nTag) -> i64,
    // ... funciones en orden estable ...
    pub reserved_tail: [u64; 8],
}
```

`struct_size` ocupa el padding que ya existe tras `version` en las NXL
actuales; sigue siendo compatible con la convención “version-first”. El cliente
comprueba `version == 1` y `struct_size >= I18N_ABI_MIN_SIZE`; si no, usa la
fachada legacy o muestra un error controlado.

### 6.2 Tipos de datos

```rust
/// Etiqueta BCP 47 canónica. `len` <= 64.
#[repr(C)]
pub struct I18nTag {
    pub bytes: [u8; 64],
    pub len: u8,
    pub _pad: [u8; 3],
}

/// Resultado de parseo: componentes; `present` es una máscara.
#[repr(C)]
pub struct I18nTagParts {
    pub language: [u8; 8],
    pub script: [u8; 4],
    pub region: [u8; 4],
    pub variants_len: u16,
    pub extensions_len: u16,
    pub present: u32,
}

/// Vista de un catálogo NLT validado; apunta a memoria del llamante.
#[repr(C)]
pub struct I18nCatalog {
    pub magic: u32,          // 'I18C'
    pub abi_version: u16,
    pub format_version: u16,
    pub domain: [u8; 32],
    pub domain_len: u8,
    pub flags: u8,
    pub _pad: [u8; 2],
    pub locale: I18nTag,
    pub payload: *const u8,
    pub payload_len: usize,
    pub region: *const u8,
    pub region_len: usize,
    pub entry_count: u32,
    pub language_id: u32,
    pub _reserved: [u64; 4],
}

/// Valor tipado para mensajes y formatos.
#[repr(C)]
pub struct I18nValue {
    pub kind: u32,        // STR, I64, DECIMAL, CURRENCY, PERCENT, DATE, TIME, UNIT
    pub flags: u32,       // long/short, 12/24h, etc.
    pub unit: u32,        // unidad o código de moneda empaquetado
    pub scale: u8,        // decimales significativos para DECIMAL/PERCENT
    pub _pad: [u8; 7],
    pub i64_value: i64,
    pub text: *const u8,
    pub text_len: usize,
    pub aux0: u32,
    pub aux1: u32,
}

/// Fecha civil (sin zona horaria).
#[repr(C)]
pub struct I18nDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub weekday: u8, // 1 = lunes ... 7 = domingo; 0 = desconocido
    pub _pad: [u8; 3],
}

/// Hora civil (sin zona horaria).
#[repr(C)]
pub struct I18nTime {
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub millis: u16,
    pub _pad: u8,
}
```

`I18nValue` es deliberadamente “ancho” para evitar uniones ABI. El cliente
construye valores con constructores seguros en `libi18n`; la NXL solo lee.

### 6.3 Funciones exportadas

| Función | Propósito | Notas |
| --- | --- | --- |
| `i18n_tag_parse` | Valida y canonicaliza un tag BCP 47 | No consulta el registro IANA; valida sintaxis y forma |
| `i18n_tag_parts` | Descompone un tag canónico | Para herramientas y depuración |
| `i18n_locale_chain` | Cadena de fallback para un tag | Máx. 6; deduplicada; incluye `en-US` |
| `i18n_locale_match` | Mejor locale disponible para una lista | Sin asignación; recorre candidatos |
| `i18n_catalog_open` | Valida un NLT y rellena `I18nCatalog` | No copia; el buffer debe vivir |
| `i18n_catalog_info` | Dominio, locale, entradas, flags | Para diagnóstico |
| `i18n_catalog_get` | Mensaje por ID | `NotFound` si falta |
| `i18n_catalog_get_plural` | Grupo plural + selección | `n` como `I18nValue` decimal |
| `i18n_message_format` | Mensaje + argumentos tipados | Placeholders `{0}`, `{1}` |
| `i18n_format_number` | Número decimal/entero | Perfil regional |
| `i18n_format_currency` | Moneda ISO 4217 | Código + unidades menores |
| `i18n_format_percent` | Porcentaje | Valor escalado |
| `i18n_format_date` | Fecha civil | Patrón corto/largo o explícito |
| `i18n_format_time` | Hora civil | 12/24h del perfil |
| `i18n_format_unit` | Unidad de medida | Conjunto acotado |
| `i18n_plural_category` | Categoría CLDR para un valor | Útil para tests/herramientas |
| `i18n_profile_open` | Valida un perfil de locale | Igual que catálogo, dominio reservado |
| `i18n_profile_info` | Metadatos del perfil | Números, calendario, unidades |
| `i18n_rtl` | Dirección del locale | Del perfil; no adivina por idioma |
| `i18n_capabilities` | Flags de features/versión de datos | Negociación básica |
| `i18n_resource_validate` | Valida sin abrir | Para instaladores |

No se exporta ninguna función de escritura de preferencias. Escribir es
responsabilidad de `libi18n`/Cm.

### 6.4 Fachada Rust (`libi18n`)

```rust
pub struct Context { /* buffers + caché; !Sync */ }

impl Context {
    pub const fn new() -> Self;

    pub fn init(&mut self, scope: Scope) -> Result<(), Error>;
    pub fn locale(&self) -> Locale;
    pub fn format_locale(&self) -> Locale;
    pub fn set_locale(&mut self, locale: Locale) -> Result<(), Error>;
    pub fn available(&self) -> Result<AvailableLocales<'_>, Error>;

    pub fn tr<'a>(&'a mut self, key: Key) -> Result<&'a str, Error>;
    pub fn tr_into<'a>(&'a mut self, key: Key, out: &'a mut [u8])
        -> Result<&'a str, Error>;
    pub fn tr_args<'a>(&'a mut self, key: Key, args: &[Value], out: &'a mut [u8])
        -> Result<&'a str, Error>;
    pub fn plural<'a>(&'a mut self, key: Key, n: Value, out: &'a mut [u8])
        -> Result<&'a str, Error>;

    pub fn number<'a>(&'a self, v: Value, out: &'a mut [u8]) -> Result<&'a str, Error>;
    pub fn currency<'a>(&'a self, code: CurrencyCode, minor: i64, out: &'a mut [u8])
        -> Result<&'a str, Error>;
    pub fn percent<'a>(&'a self, v: Value, out: &'a mut [u8]) -> Result<&'a str, Error>;
    pub fn date<'a>(&'a self, d: Date, style: DateStyle, out: &'a mut [u8])
        -> Result<&'a str, Error>;
    pub fn time<'a>(&'a self, t: Time, style: TimeStyle, out: &'a mut [u8])
        -> Result<&'a str, Error>;
    pub fn unit<'a>(&'a self, u: Unit, v: Value, out: &'a mut [u8])
        -> Result<&'a str, Error>;

    pub fn set_preference(&mut self, scope: Scope, tag: Locale) -> Result<(), Error>;
    pub fn invalidate(&mut self);
}
```

`Key` es un `u32` resuelto en compile-time por `nltc`/keymap; no se aceptan
cadenas traducidas como identificadores. Para herramientas dinámicas existe
`Key::from_id(domain, id)` con validación de dominio.

### 6.5 Gestión de errores

| Código | Nombre | Significado |
| --- | --- | --- |
| `0` | `OK` | Operación correcta |
| `-1` | `INVALID_ARGUMENT` | Puntero nulo, longitud inválida, tag mal formado |
| `-2` | `BUFFER_TOO_SMALL` | `out_len` contiene el tamaño necesario |
| `-3` | `NOT_FOUND` | Clave, locale o recurso ausente |
| `-4` | `BAD_FORMAT` | NLT/perfil inválido, índice/offset/UTF-8 incorrecto |
| `-5` | `UNSUPPORTED` | Feature/formato/versión no soportada |
| `-6` | `TOO_LARGE` | Recurso o patrón supera el límite |
| `-7` | `CHECKSUM` | CRC32 incorrecto |
| `-8` | `SIGNATURE` | Firma ausente o rechazada |
| `-9` | `PERMISSION` | Escritura no autorizada (solo `libi18n`) |
| `-10` | `IO` | Error de VFS/Ob |
| `-11` | `CORRUPT_STATE` | Descriptor de catálogo manipulado |

Reglas:

- Nunca `panic`, nunca `unwrap` en la NXL.
- Un mensaje ausente devuelve `NOT_FOUND` y un marcador estable
  (`⟦domain:id⟧` o `#id` en modo compatibilidad). El marcador no se considera
  una traducción válida.
- Un catálogo corrupto no invalida el resto: `libi18n` pasa al siguiente
  candidato de la cadena.
- Si todos fallan, se devuelve el marcador y `Unavailable`; la app decide si
  oculta el texto o muestra el ID.

### 6.6 Memoria y ownership

| Regla | Detalle |
| --- | --- |
| Sin asignación en la NXL | Todos los buffers son del llamante |
| Sin retención de punteros | La NXL no guarda nada entre llamadas |
| `I18nCatalog` prestado | `payload`/`region` apuntan al buffer del llamante; deben sobrevivir al catálogo |
| Resultados prestados | Un `&str` devuelto apunta al catálogo; no sobrevive a la recarga/liberación |
| Salida truncada | Se escribe UTF-8 válido hasta `cap`, NUL si `cap > 0`, y se devuelve el tamaño necesario |
| Sin solapamiento | `out` no puede solapar la entrada; se documenta y se valida si es posible |
| Sin alineación especial | Los buffers pueden ser `[u8]`; la NXL lee con `read_unaligned` si hace falta |

### 6.7 Versionado y compatibilidad ABI

- `I18N_ABI_VERSION = 1`; `I18N_ABI_MIN_SIZE` = offset de la última función
  obligatoria + 8.
- Un cliente solo usa la tabla si `version == 1` y `struct_size` cubre las
  funciones que necesita.
- Las funciones nuevas se añaden **al final**; nunca se reordenan ni se cambia
  la firma de una existente.
- Cambiar una firma o el layout de un struct = versión 2 + nueva NXL. El
  cargador actual no negocia; el cliente debe fallar de forma controlada.
- `libi18n` puede usar la fachada `libneodos::i18n` como fallback si
  `i18n.nxl` no está o su ABI no es compatible. Ese fallback es temporal y se
  elimina al final de la migración.

### 6.8 Comportamiento ante recursos inexistentes

| Caso | Comportamiento |
| --- | --- |
| Falta el catálogo de la app en el locale pedido | Se prueba la cadena; si no, `NOT_FOUND` con marcador |
| Falta una clave concreta | Se prueba el mismo ID en el catálogo de fallback; si no, `NOT_FOUND` |
| Falta el perfil de locale | Se usa el perfil de `en-US`; se marca `degraded` en diagnóstico |
| Perfil corrupto | Se ignora y se pasa al siguiente; nunca se mezcla un perfil a medias |
| Idioma no instalado | `available()` no lo lista; una petición explícita cae al fallback |
| App sin catálogo | Se usa `en-US` si existe; si no, marcador |
| Clave con argumentos incompatibles | `INVALID_ARGUMENT`; no se formatea parcialmente |

---

## 7. Modelo de recursos lingüísticos

### 7.1 Reutilización de NLTv3

Se mantiene el contenedor NLTv3:

- header de 64 bytes, índice ordenado, payload UTF-8/UTF-16, CRC32, LZSS,
  bloque regional opcional, firma Ed25519 opcional;
- compatibilidad de lectura NLTv2;
- `nltc` sigue siendo el compilador.

No se crea un formato binario nuevo en la v1. Las extensiones se hacen dentro
del bloque regional, que ya tiene un byte de versión.

### 7.2 Dos tipos de recurso

| Recurso | Dominio | Contenido | Frecuencia |
| --- | --- | --- | --- |
| Catálogo de app | `<app>` | Mensajes, plurales de la app | Por app y locale |
| Perfil de locale | `__locale__` (reservado) | Números, fechas, moneda, unidades, reglas de plural, nombres de calendario | Uno por locale |

El perfil evita duplicar datos regionales en cada app (problema actual:
`i18n_region()` toma el primero que encuentra). `libi18n` carga un perfil por
locale y lo comparte entre todos los catálogos de ese locale dentro del proceso.

### 7.3 Bloque regional v2 (TLV)

```text
u8  version = 2
u8  flags
u16 block_count
repetido block_count veces:
    u16 type
    u16 len
    u8  block_version
    u8  reserved[3]
    u32 crc32
    u8  payload[len]
```

Tipos iniciales:

| Tipo | Nombre | Contenido |
| --- | --- | --- |
| 1 | Number | separadores, agrupación primaria/secundaria, dígitos, signo, patrón |
| 2 | Currency | símbolo, código, placement, decimales, spacing |
| 3 | Date | patrones corto/largo, nombres de mes/día, era, primer día de semana |
| 4 | Time | patrón 12/24h, AM/PM, separadores |
| 5 | Unit | patrones por unidad y estilo (long/short) |
| 6 | Plural | reglas cardinales (y ordinales opcionales) |
| 7 | Week | primer día, días de fin de semana, min days |
| 8 | Text | dirección, mayúsculas, medida (métrico/imperial) |

Cada bloque lleva su propio CRC32 porque el CRC del header NLT solo cubre el
payload, no el bloque regional. Un bloque desconocido se ignora; uno corrupto
invalida el perfil.

### 7.4 Reglas de plural

Las reglas se generan desde CLDR y se almacenan como bytecode RPN compacto,
no como código ejecutable:

```text
u8  version = 1
u8  category_count
repetido:
    u8 category        // 0..5
    u16 rule_len
    u8  rule[rule_len] // RPN
```

Operandos: `n`, `i`, `v`, `w`, `f`, `t`, `e`, `c`.
Operaciones: `push_const`, `push_operand`, `mod`, `eq`, `neq`, `lt`, `gt`,
`in_range`, `and`, `or`, `not`.
Límites: 64 operaciones por regla, 8 niveles de pila, 6 categorías. El
compilador valida; el runtime rechaza si se excede.

Ventajas frente al `match` actual:

- cubre catalán/francés/ruso/polaco/checo/árabe correctamente;
- añadir un idioma no requiere recompilar `i18n.nxl`;
- el bytecode es auditable y testeable con vectores CLDR;
- el coste por llamada es lineal en el número de operaciones (decenas).

La regla `other` es obligatoria; si falta una categoría, se usa `other` y luego
la primera no vacía, como hoy.

### 7.5 Identificadores y contextos

- ID numérico estable por dominio; el dominio se declara en el header
  (`application_id` + cadena en el perfil/catálogo).
- IDs de app: `>= 1000`. IDs `1..999` reservados para el perfil de locale.
- Claves simbólicas: `<app>.<CONTEXT>.<NAME>` (por ejemplo,
  `neoshell.ERROR.DISK_FULL`). El contexto es autoría, no una cadena
  traducida; el ID sigue siendo la identidad.
- El keymap de `nltc` sigue resolviendo en compile-time; un typo es error de
  build.
- No se usan cadenas en inglés como identificadores internos.
- Para mensajes compartidos se define el dominio `common` (IDs propios), con
  fallback `app → common → en-US`.

### 7.6 Identidad y versionado de recursos

Cada recurso declara:

- `format`: `NLT3` (y `profile v2` en el bloque regional);
- `locale`: tag BCP 47 canónico, almacenado como entrada reservada del perfil
  y como `language_id` en el header (el ID es solo una pista; la etiqueta es la
  identidad real);
- `domain`: app o `__locale__`;
- `content_version`: semver del pack (en el manifiesto, no en el NLT);
- `crc32` y, opcionalmente, `ed25519`.

No se confía solo en `language_id`: `lang_to_id` trunca a 16 bytes y usa un
hash de 16 bits (`libnlt/src/lang.rs:10-45`), por lo que puede colisionar. La
etiqueta canónica completa es la clave.

### 7.7 Organización en disco y distribución

Ruta real del runtime:

```text
C:\NeoDOS\System\Globalization\
  en-US\
    <app>.nlt
    __locale__.nlt
  es-ES\
    ...
  es\                 # reparto por límite de hoja NE2
    <app>.nlt
    __locale__.nlt
```

El runtime ya consulta `<locale>`, `<lang>` y `en-US`
(`libneodos/src/i18n.rs:353-358`). `neodev` reparte los NLT entre `<locale>` y
`<lang>` porque una hoja NE2 admite ~28 entradas y un idioma tiene ~47
(`neodev/src/image.rs:735-790`). El instalador de packs debe reproducir ese
reparto o el runtime debe enumerar ambos directorios. **No se debe asumir un
único directorio por locale.**

Un **pack de idioma** es un directorio con:

```text
locale-pack.toml        # manifiesto (solo instalador/herramientas)
<app>.nlt
__locale__.nlt
```

Manifiesto propuesto (TOML, legible, sin formato binario nuevo):

```toml
[pack]
tag = "es-ES"
version = "1.0.0"
min_i18n_abi = 1
format = "nlt3-profile2"
license = "..."

[[files]]
path = "es-ES/neoshell.nlt"
sha256 = "..."
size = 1234

[[files]]
path = "es/neoshell.nlt"   # reparto NE2
sha256 = "..."
size = 1234
```

El runtime **no necesita** el manifiesto; solo lo usan el instalador y
`neolocale`. Esto mantiene el arranque simple y el sistema funcional sin
conexión.

### 7.8 Validación e integridad

Validaciones obligatorias en `catalog_open`/`profile_open`:

1. Tamaño mínimo/máximo; magic y versión.
2. `payload_offset`, `payload_size`, `payload_stored`, `region_offset/size`
   dentro del fichero.
3. Índice: `entry_count * entry_size <= payload_size`; IDs estrictamente
   ascendentes; offsets dentro del payload; cadenas NUL-terminadas y UTF-8
   válido.
4. CRC32 del payload (NLTv3); CRC32 de cada bloque regional v2.
5. Descompresión LZSS con salida acotada; sin ventana fuera de rango.
6. UTF-16: pares sustitutos válidos; salida acotada.
7. Plural: categorías válidas, `other` presente, bytecode dentro de límites.
8. Perfil: bloques conocidos, longitudes coherentes, patrones dentro de límite.
9. Firma: si el flag está puesto, verificar Ed25519; si la política exige
   firma, rechazar los no firmados.
10. Locale: tag canónico válido y coherente con el contenido.

Un fallo en cualquier paso devuelve error; nunca se usa un recurso parcial.

### 7.9 Instalación, eliminación y actualización

| Operación | Propuesta |
| --- | --- |
| Instalar | Copiar a un directorio temporal del mismo volumen, validar, renombrar; si el VFS no permite rename atómico, documentar la limitación y usar “instalar en staging + activar” |
| Eliminar | Borrar los ficheros del pack; el runtime tolera ausencias y cae al fallback |
| Actualizar | Instalar versión nueva en staging, validar, cambiar un puntero/versión en el manifiesto, borrar la anterior |
| Sin conexión | Todo funciona con packs locales; no se consulta red |
| NeoDOS Update | Opcional: un pack puede distribuirse como `.nxp`; no se introduce dependencia obligatoria |

El VFS actual no tiene `fsync` ni replace atómico
(`docs/design/libupdate-neoupdate-design.md:22-35`), así que la atomicidad
estricta es un prerrequisito para la fase 5. En la v1 se puede instalar con
validación previa y recuperación manual; el diseño no debe prometer atomicidad
que el FS no ofrece.

---

## 8. Gestión de preferencias

### 8.1 Niveles y precedencia

| Prioridad | Ámbito | Dónde | Quién escribe |
| --- | --- | --- | --- |
| 1 | Explícito de la llamada | Parámetro `Locale` | La app (no persiste) |
| 2 | Por app (opcional) | `\Registry\User\<SID>\Software\<app>\International\Locale` | El propietario |
| 3 | Por usuario | `\Registry\User\<SID>\Control Panel\International\Locale` | El propietario (o admin) |
| 4 | Sistema | `\Registry\Machine\System\CurrentControlSet\Control\Locale` | Administrador |
| 5 | Fallback integrado | `en-US` | Constante de la biblioteca |

Una app **puede** ignorar la preferencia del usuario y usar un locale explícito
(por ejemplo, un visor de documentos que respeta el idioma del documento). Eso
no cambia la preferencia persistida.

### 8.2 Esquema del Registry

Sistema (compatible con lo existente):

```text
\Registry\Machine\System\CurrentControlSet\Control\Locale
  Language      REG_SZ   "es-ES"                 # existente
  LanguageList  REG_SZ   "es-ES,ca-ES,en-US"     # opcional, ordenado
  Format        REG_SZ   "es-ES"                 # opcional, formato regional
```

Usuario (issue #92):

```text
\Registry\User\<SID>\Control Panel\International\Locale
  Language      REG_SZ
  LanguageList  REG_SZ
  Format        REG_SZ
```

App (opt-in, solo si está justificado):

```text
\Registry\User\<SID>\Software\<app>\International\Locale
  Language      REG_SZ
  Format        REG_SZ
```

No se usa `REG_MULTI_SZ` porque el Cm actual solo soporta `REG_SZ`,
`REG_DWORD` y `REG_BINARY`. La lista se separa por comas o punto y coma y se
valida al leer. Valores desconocidos o corruptos se ignoran y se pasa al
siguiente nivel.

### 8.3 Lectura y escritura

- `libi18n::Context::init(scope)` lee la jerarquía y resuelve una vez; no
  consulta el Registry en cada `tr()`.
- `set_preference(scope, tag)` valida el tag con `i18n_tag_parse`, abre la clave
  correspondiente con `libneodos::registry::RegistryKey`, escribe y hace flush.
- El kernel Cm aplica la ACL. `i18n.nxl` no escribe y no conoce el Registry.
- Si la escritura falla por permisos, se devuelve `PermissionDenied` y no se
  cambia la caché local.
- `invalidate()` fuerza recarga de catálogos/perfil tras un cambio.

### 8.4 Requisitos previos para el ámbito de usuario

1. Montar un hive de usuario en `\Registry\User\<SID>` al crear la sesión
   (hoy no existe; `cm/init.rs` solo crea el directorio).
2. Aplicar ACL por SID en ese hive: propietario lectura/escritura; admin total;
   otros sin acceso.
3. Limitar el número de hives montados (`MAX_HIVES = 8`): si hay más sesiones,
   usar un único hive `USERS` con subclaves por SID o desmontar al cerrar
   sesión. Decisión pendiente (§15).
4. Persistir el hive con flush al cerrar sesión; el Cm actual no garantiza
   durabilidad.

Sin 1–2, el locale por usuario puede diseñarse pero no implementarse de forma
segura. La fase 2a (sistema + explícito) no está bloqueada; la 2b sí.

### 8.5 Valores por defecto y migración

- Si no hay `Language`, se usa `en-US` (comportamiento actual).
- Si `Language` no es un tag válido, se ignora y se registra un diagnóstico; no
  se reescribe silenciosamente.
- Si `Format` falta, se usa el primer idioma de `LanguageList` o `Language`.
- La clave actual `\Control\Locale\Language` se conserva; no se migra ni se
  duplica. `LanguageList` y `Format` son aditivos.
- `nxlocale set` debe escribir el ámbito solicitado; por defecto, sistema para
  admin y usuario para no-admin (decisión de UX pendiente).

---

## 9. Integración con NeoDOS

### 9.1 `libneodos`

- Mantener la API actual como fachada de compatibilidad:
  `i18n_init`, `i18n_language`, `i18n_get_id`, `tr!`, etc.
- La fachada delega en `libi18n` cuando está disponible; si no, conserva el
  runtime actual (modo legacy).
- Añadir `libneodos::i18n::loadlib_path()` o reutilizar
  `libneodos::nxl::library_path("i18n")` para resolver la ruta.
- No duplicar reglas: `i18n_format_*` de `libneodos` se convierten en wrappers
  finos de `libi18n`.
- El `RegistryKey` y `res` existentes se reutilizan; no se crean APIs paralelas.

### 9.2 `libneocfg` / NeoCfg

- `LocaleOps` se implementa sobre `libi18n` con dos ámbitos: `System` y `User`.
- La UI muestra el locale efectivo, el de formato, los disponibles y el origen
  (sistema/usuario/app).
- Si una escritura falla por permisos, muestra “no aplicado” en lugar de fingir
  éxito.
- No accede a Cm directamente; usa `libi18n`.

### 9.3 Registry

- Sigue siendo la fuente de verdad; la NXL no almacena preferencias.
- Añadir política de autorización Cm para `\Control\Locale` (admin) y para
  `\Registry\User\<SID>` (propietario/admin), sin syscall nueva.
- Mantener `Language` compatible; añadir `LanguageList`/`Format` como valores
  opcionales.
- Los hives de usuario necesitan un ciclo de vida (montar/desmontar/flush).

### 9.4 Usuarios y sesiones

- `ObTokenInfo.sid` identifica al usuario; `ObSessionInfo` da el nombre.
- `libi18n` solo lee/escribe el hive del SID actual; nunca el de otro usuario.
- En logon se resuelve el locale de usuario; si no existe, se hereda el del
  sistema.
- En logoff se invalida la caché del contexto y se hace flush del hive (si
  aplica).

### 9.5 Sistema de archivos y recursos

- Rutas de sistema: `C:\NeoDOS\System\Globalization\<locale>\<app>.nlt`.
- Recursos de app: `C:\NeoDOS\System\<app>\resources\locale\<locale>\<app>.nlt`
  (la ruta real de `res.rs`, no la de la documentación antigua).
- `libi18n` centraliza la resolución: primero recurso de app, luego sistema,
  luego fallback. No duplicar la lógica en cada app.
- El reparto `<locale>/<lang>` se soporta enumerando/probando ambos.
- Los packs se instalan como ficheros; no se añaden tipos de objeto ni syscalls.

### 9.6 `libtimezone`

- `i18n.nxl` no convierte zonas horarias.
- `libi18n::date/time` reciben una fecha/hora civil ya resuelta por
  `libtimezone` (o por el kernel `LocalDateTime`).
- Si se necesita mostrar el offset, se pasa como dato (`+02:00`); no se
  interpreta TZDB.
- Cuando `libtimezone` exista, `libi18n` puede ofrecer un helper
  `format_zoned(instant, zone, style)` que llama a `libtimezone` y luego a la
  NXL. Ese helper no vive en la NXL.

### 9.7 Herramientas CLI

| Herramienta | Cambios |
| --- | --- |
| `nxlocale` | `current`, `list`, `region`, `set --system\|--user\|--app`, `validate`; muestra el origen y el locale de formato |
| `neolocale` | `validate`, `stats`, `diff`, `check`, `create`, `pack` (manifiesto), `verify` |
| `nltc` | `--profile`, reglas de plural, IDs reservados, `--dump-rules`, validación de contexto |
| `neocfg` | Módulo Locale real, con sistema/usuario y confirmación |
| `datetime` | Usa `libi18n` para fecha/hora; `/U` sigue mostrando UTC |
| `neoshell` | Migra mensajes a `tr!`/`libi18n`; no hardcodea texto visible |

### 9.8 Paquetes y actualizaciones

- Un pack de idioma puede ser un `.nxp` con recursos; no se exige.
- `libupdate`/`neoupdate` no son dependencias: si existen, instalan el pack;
  si no, `neolocale install` copia y valida.
- El manifiesto y las firmas son opcionales en desarrollo; en producción se
  activan cuando exista gestión de claves (#582).
- El sistema debe funcionar sin Internet: los packs se distribuyen en la imagen
  o en medios locales.

### 9.9 Evitar duplicaciones y ciclos

- Una sola implementación de reglas: `i18n.nxl`/`libnlt`; `libneodos` no
  reimplementa plurales.
- Una sola lectura de preferencias: `libi18n`; `neocfg`/`nxlocale` no leen Cm
  por su cuenta.
- Una sola resolución de rutas: `libi18n`; `res` sigue siendo el wrapper de
  bajo nivel.
- El kernel no conoce NLT ni CLDR.
- `libtimezone` no depende de i18n; la dependencia es de la app/libi18n.

---

## 10. Modelo de seguridad

### 10.1 Fronteras de confianza reales

| Frontera | Estado actual | Implicación |
| --- | --- | --- |
| Proceso ↔ proceso | **No hay aislamiento de memoria** (una CR3, ventana de usuario global) | La NXL no puede garantizar confidencialidad entre usuarios |
| Proceso ↔ NXL | Región compartida, segmentos RW accesibles | Un proceso puede escribir el `.data` de la NXL si existe |
| App ↔ preferencias | Cm sin ACL salvo trust store | Cualquiera puede escribir `Locale` |
| Usuario ↔ usuario | Hive de usuario no montado | No hay separación persistente por usuario |
| Recurso ↔ código | NLT es dato, no código | Un NLT malformado no ejecuta código, pero puede causar DoS/crash |

**Conclusión:** `i18n.nxl` es un componente de calidad y consistencia, **no una
frontera de seguridad**. El diseño debe evitar empeorar el modelo y documentar
lo que el kernel aún no garantiza.

### 10.2 Quién puede consultar y modificar

| Operación | Autorización propuesta | Estado actual |
| --- | --- | --- |
| Leer locale del sistema | Cualquiera | Permitido |
| Leer locale del usuario actual | El propietario y admin | Bloqueado: hive no montado |
| Leer locale de otro usuario | Denegado | No aplicable aún |
| Leer locale por app | El propietario | Bloqueado: hive no montado |
| Escribir locale del sistema | Administrador | **No aplicado**; cualquiera puede |
| Escribir locale del usuario | Propietario y admin | Bloqueado: hive/ACL |
| Escribir locale de app | Propietario | Bloqueado: hive/ACL |
| Escribir preferencias desde una app | Solo su ámbito | Depende de ACL |

La NXL no toma decisiones de identidad; no recibe SID ni token. `libi18n` lee el
SID del token y elige la clave; el kernel autoriza. Si el kernel no autoriza, la
biblioteca no puede suplirlo.

### 10.3 Validación de recursos

- Parseo seguro en Rust `no_std`, sin `unsafe` salvo la frontera ABI.
- Todas las longitudes y offsets se comprueban con aritmética checked.
- Sin recursión no acotada; sin bucles que dependan de un contador del fichero
  sin límite.
- Descompresión con salida máxima `MAX_RESOURCE`; si excede, error.
- Patrones y reglas con longitud máxima; número máximo de operaciones.
- UTF-8/UTF-16 validados; un surrogate suelto invalida el recurso.
- CRC32 por payload y por bloque regional; firma opcional.
- Un recurso inválido se descarta; no se “repara” ni se usa parcialmente.

### 10.4 Límites de memoria y DoS

| Límite | Valor propuesto | Razón |
| --- | --- | --- |
| Tamaño de catálogo/perfil | 8 KiB | Cubre el mayor actual (1.4 KiB) con margen; evita .bss enorme |
| Catálogos por contexto | 4 | App + `common` + fallback + margen |
| Perfiles por contexto | 1 | Un formato regional efectivo |
| Buffers de scratch | 2 × 8 KiB | Descompresión/UTF-16 |
| Entradas por catálogo | 4096 | Índice de 12 B → 48 KiB; se valida contra tamaño |
| Longitud de mensaje | 4 KiB | Salida acotada |
| Longitud de patrón | 256 B | Suficiente para fechas/unidades |
| Operaciones de plural | 64 | Reglas CLDR reales usan muchas menos |
| Tags | 64 B | BCP 47 recomienda soportar ≥35 |
| Profundidad de anidamiento | 0 (sin recursión) | Simplicidad |

La huella por proceso propuesta es ~56 KiB (4×8 + 8 + 2×8), menor que los
~88 KiB actuales. El contexto se puede colocar en `.bss` del binario o en heap;
`libi18n` no reserva memoria dinámica por defecto.

### 10.5 Ficheros corruptos o maliciosos

| Escenario | Respuesta |
| --- | --- |
| Header truncado | `BAD_FORMAT`; se pasa al siguiente locale |
| CRC incorrecto | `CHECKSUM`; se descarta |
| Índice desordenado | `BAD_FORMAT`; se descarta |
| Offset fuera de rango | `BAD_FORMAT`; se descarta |
| LZSS con salida excesiva | `TOO_LARGE`; se descarta |
| UTF-16 con surrogate inválido | `BAD_FORMAT`; se descarta |
| Regla de plural con stack overflow | `BAD_FORMAT`; se descarta |
| Firma inválida | `SIGNATURE`; se descarta si la política lo exige |
| Perfil con bloque desconocido | Se ignora el bloque; el resto se usa |
| Perfil con bloque corrupto | Se descarta el perfil completo |

Nunca se ejecuta código del recurso; no hay `dlopen` de datos.

### 10.6 Aislamiento entre usuarios

Requisitos para poder afirmarlo:

1. Hive de usuario montado y con ACL por SID.
2. Cm aplica ACL en open/create/set/delete, no solo en trust store.
3. El locale del sistema es admin-only.
4. `libi18n` deriva el SID del token, no de un parámetro de la app.
5. Pruebas negativas: usuario A no puede leer/escribir el locale de B; no-admin
   no puede escribir el del sistema.

Mientras 1–2 no existan, el diseño puede implementar la *API* pero no la
*garantía*. Se documenta como blocker, no se simula con comprobaciones en
userland que un proceso malicioso puede saltarse.

### 10.7 Firmas y cadena de suministro

- NLTv3 ya soporta Ed25519; la verificación está desactivada por defecto.
- Propuesta: firmar los packs de idioma en release; aceptar sin firma en
  desarrollo con un flag explícito; `i18n-require-signed` en imágenes
  hardened.
- La firma cubre header + payload + bloque regional (todo antes de la firma).
- La clave pública va en `libi18n`/NXL compilada; la rotación es un problema
  aparte (#582).
- No se introduce una PKI nueva; se reutiliza el trabajo de firmas NLT.

---

## 11. Rendimiento y límites

### 11.1 Presupuesto de slots NXL

| Slot | Uso | Estado |
| --- | --- | --- |
| 0 | `fs.nxl` (legacy) | Boot |
| 1 | `math.nxl` (PIE) | Bajo demanda |
| 2 | `console.nxl` (PIE) | Bajo demanda |
| 3 | `net.nxl` (PIE) | Bajo demanda |
| 4 | `i18n.nxl` (PIE) | Nuevo, bajo demanda |
| 5–7 | Libres | Reserva |

No hay unload: una vez cargada, `i18n.nxl` permanece. Es aceptable porque es
una dependencia común; no se debe diseñar “un NXL por locale”.

### 11.2 Tamaño de la NXL

Estimación: `libnlt` (parser, LZSS, UTF-16, CRC, reglas) + motor de formato +
tablas de unidades = 40–64 KiB compilado. Cabe en 256 KiB con margen. La cifra
real debe medirse en la fase 1; si supera 128 KiB, revisar el alcance (por
ejemplo, mover unidades a datos).

### 11.3 Carga bajo demanda

- No se cargan todos los idiomas.
- `libi18n` carga como máximo 4 catálogos y 1 perfil por contexto.
- El perfil se carga la primera vez que se formatea; si la app solo traduce, no
  se carga.
- La cadena de fallback se calcula una vez por cambio de locale.
- No se escanea el directorio en cada llamada; se cachea la lista y se invalida
  con `rescan()`.

### 11.4 Coste de las operaciones

| Operación | Complejidad | Comentario |
| --- | --- | --- |
| `tag_parse` | O(len) ≤ 64 | Sin tablas IANA |
| `locale_chain` | O(1) | Máx. 6 candidatos |
| `catalog_open` | O(n) | Validación + CRC; n ≤ 8 KiB |
| `catalog_get` | O(log m) | Búsqueda binaria; m ≤ 4096 |
| `message_format` | O(len + args) | Sin asignación |
| `plural` | O(ops) | ≤ 64 ops |
| `format_number` | O(digits) | ≤ 20 dígitos |
| `format_date` | O(pattern) | ≤ 256 B |

### 11.5 Concurrencia y caché

- Sin locks en la NXL.
- `libi18n::Context` es de un solo thread; el llamante sincroniza si lo comparte.
- No hay caché global entre procesos; cada proceso paga su propia carga (los
  catálogos son pequeños, ~1–2 KiB).
- Si en el futuro se quiere una caché compartida, requiere un mecanismo de
  sincronización seguro (futex/Ob) y un análisis de fugas; no se incluye en v1.

### 11.6 Medidas de la fase 1

Medido en QEMU (kernel 1125 tests, un catálogo de prueba):

| Medida | Valor |
| --- | --- |
| `i18n.nxl` (release, PIE) | 10 128 bytes |
| Slots tras cargar apps + NXL | 1 slot para `i18n.nxl` (slot 5, `0x1e140000`) |
| `.data` / `.bss` de la NXL | ninguna sección (motor sin estado) |
| Catálogo corrupto | `catalog_open` devuelve `I18N_MALFORMED` |
| `catalog_get` con buffer corto | `I18N_BUFFER_SMALL` + tamaño requerido |

Pendiente de medir: tiempo de `catalog_open`/`tr` en VBox, consumo con 1–4
catálogos y packs incompletos (fases 3 y 5).

---

## 12. Compatibilidad y versionado

### 12.1 Matriz de estándares

| Estándar | Uso en NeoDOS | Subconjunto | No adoptado |
| --- | --- | --- | --- |
| BCP 47 (RFC 5646/5647) | Identificadores de locale | Sintaxis, canonicalización de caja, language/script/region/variants/extensions, private use | Validación completa contra el registro IANA, extlang/grandfathered completos |
| Unicode / UTF-8 | Codificación de recursos y API | UTF-8 válido; UTF-16LE de entrada | Normalización en runtime, collation, segmentación |
| CLDR | Plurales, números, fechas, moneda, unidades | Cardinales, patrones decimales/fechas, moneda, unidades comunes | Collation, calendarios no gregorianos, nombres de zona, formatos de lista |
| ICU | Referencia arquitectónica | Separación locale/mensajes/formatos/plural | ICU4C/ICU4X como dependencia |
| ISO 4217 | Monedas | Código alfa-3, decimales | Metales/precios históricos |
| ISO 8601 | Fechas/horas internas | Fecha civil, hora civil | Duración/intervalos complejos |
| NLTv3 | Contenedor | v2 lectura, v3 escritura | NLTv4 (solo si hace falta) |

### 12.2 BCP 47: subconjunto práctico

- Aceptar `lang`, `lang-Script`, `lang-REGION`, `lang-Script-REGION`,
  variantes y extensiones; private use `x-...` se conserva pero no se
  interpreta.
- Canonicalizar caja: idioma minúsculas, script Titlecase, región mayúsculas.
- No se valida contra la IANA Language Subtag Registry (no se embarca una copia
  de ~200 KiB); se valida la forma y se aceptan tags bien formados.
- `und` se trata como “sin determinar”; el fallback termina en `en-US`.
- La identidad real es la cadena canónica, no `language_id`.
- La cadena de fallback: exacta → sin variantes → sin extensiones →
  `lang-Script` → `lang` → `en-US`. No se inventa una región si el tag no la
  tiene; se puede usar una tabla de “likely subtags” pequeña y versionada, pero
  es opcional.

### 12.3 Unicode y UTF-8

- Los recursos se almacenan en UTF-8 (o UTF-16LE transitorio).
- El compilador exige NFC para las cadenas fuente; el runtime no normaliza
  (normalizar en cada llamada sería caro y propenso a errores).
- La API devuelve UTF-8; las apps de consola lo escriben tal cual.
- Bidi: se mantiene el reorder simple actual para consola; no se implementa
  UAX #9 completo. El perfil declara `rtl`; no se adivina por idioma.

### 12.4 CLDR: datos, no código

- Se pincha una versión de CLDR (por ejemplo, la vigente al implementar) y se
  generan tablas con un script de build; la versión se registra en el perfil y
  en el manifiesto.
- Se importan solo las secciones necesarias: plural rules, number patterns,
  date/time patterns, month/day names, currency digits/symbols, units comunes.
- La licencia Unicode/CLDR se respeta y se incluye en `NOTICE` del pack.
- Actualizar CLDR es regenerar datos, no recompilar la NXL.

### 12.5 ICU como referencia, no dependencia

ICU separa correctamente locale, mensajes, formatos y plurales; NeoDOS adopta
esa separación conceptual. No adopta su tamaño, su modelo de objetos ni su
dependencia de datos completos. Si en el futuro se necesita collation o
segmentación, se evalúa ICU4X como crate opcional, no como base de `i18n.nxl`.

### 12.6 Versiones

| Objeto | Versión | Regla |
| --- | --- | --- |
| ABI `i18n.nxl` | 1 | Cambio incompatible = 2; el cliente comprueba |
| Formato NLT | 3 (lectura 2) | NLTv3 estable; extensión regional v2 |
| Perfil de locale | 2 | `version` en el bloque regional |
| Pack de idioma | semver | `MAJOR` si cambia el contrato de datos; `MINOR` nuevas claves; `PATCH` correcciones |
| Claves/IDs | congelados | Un ID no se reutiliza; `nltc --require-ids` |
| API Rust `libi18n` | semver | Puede evolucionar sin romper la ABI de la NXL |

### 12.7 Compatibilidad hacia atrás

- NLTv2 se sigue leyendo.
- Los catálogos NLTv3 existentes se siguen cargando sin cambios.
- `libneodos::i18n` mantiene su API durante la migración.
- Un perfil v1 (regional) se puede leer con el parser v1; un perfil v2 requiere
  el parser nuevo. Los clientes antiguos ignoran el perfil, no fallan.
- Si `i18n.nxl` no está, la app sigue funcionando con el runtime legacy
  (degradado: plurales antiguos, sin perfiles nuevos).

---

## 13. Estrategia de pruebas

### 13.1 Principios

- Ninguna prueba se declara ejecutada sin haberla ejecutado.
- Los vectores CLDR son la referencia, no la intuición del implementador.
- Los tests de host cubren parsing/formato; los de kernel cubren carga/ABI;
  los de QEMU cubren integración real.
- Todo recurso malformado debe tener un test negativo.

### 13.2 Pruebas unitarias (host, `libnlt`/`libi18n`)

| Área | Casos |
| --- | --- |
| BCP 47 | `en`, `en-US`, `es-419`, `sr-Latn-RS`, `zh-Hant-TW`, `x-private`, tags inválidos, caja mixta, longitud máxima |
| Fallback | `es-MX` → `es-MX, es, es-ES, en-US`; `ca` → `ca, ca-ES, en-US`; tag desconocido |
| NLT | header válido/truncado, CRC, índice desordenado, offsets fuera, UTF-8 inválido, UTF-16 surrogate, LZSS bomba |
| Mensajes | ID existente/ausente, placeholders, argumentos de menos/más, llaves escapadas, buffer pequeño |
| Plural | vectores CLDR para en, es, ca, fr, ru, pl, cs, ar, ja, zh; decimales `1.0`, `1.5`; millones en ca/fr |
| Números | `en-US` 1,234.56; `es-ES` 1.234,56; negativos; cero; agrupación; sin agrupación |
| Moneda | EUR/USD/JPY; decimales 0/2/3; símbolo antes/después; código desconocido |
| Fechas | corto/largo; comillas literales; nombres de mes/día; 12/24h; AM/PM del perfil |
| Unidades | byte/KiB/MiB/GiB; m/km; kg/g; °C; long/short; fallback |
| Perfil | bloques v2, bloque desconocido, CRC por bloque, versión futura |
| ABI | `offset_of!`, `size_of`, versión, `struct_size`, alias, buffers solapados |

### 13.3 Pruebas de ABI y seguridad

- Layout freeze con `const _: () = { assert!(offset_of!(...) == ...) }` en
  `libi18n-abi`, igual que `libneodos/src/export.rs`.
- Cargar `i18n.nxl` con versión 0/2/size pequeño; debe fallar de forma
  controlada, no saltar a una dirección inválida.
- Punteros nulos, longitudes gigantes, buffers de 0/1 byte, `out_len` nulo.
- Catálogo con descriptor manipulado (`magic` incorrecto) → `CORRUPT_STATE`.
- Firma válida/inválida/ausente con y sin `require-signed`.
- Fuzz de NLT (cargo-fuzz o corpus de bytes) sin panic; ejecutar en host.
- Pruebas negativas de permisos (bloqueadas hasta ACL):
  - no-admin escribe `\Control\Locale` → `PermissionDenied`;
  - usuario A escribe `\Registry\User\<SID_B>` → `PermissionDenied`;
  - usuario A lee el locale de B → `PermissionDenied`.

### 13.4 Pruebas de kernel/NXL

- `nxl_load("C:\\NeoDOS\\Libraries\\i18n.nxl")` devuelve base no nula.
- La tabla tiene `version == 1` y `struct_size` esperado.
- Llamar `i18n_tag_parse` desde un test Ring 3 y verificar un tag canónico.
- Cargar un catálogo de prueba y obtener un mensaje conocido.
- Verificar que la NXL no tiene `.data`/`.bss` mutable (script de build o
  `readelf` en CI; si no es posible, revisión manual).
- Verificar que no se consume más de un slot y que la carga es idempotente.
- Verificar que un catálogo corrupto no tumba el proceso.

### 13.5 Pruebas de integración (QEMU/VBox)

| Escenario | Resultado esperado |
| --- | --- |
| `nxlocale` sin argumentos | Muestra locale y formato |
| `nxlocale list` | Lista `ca-ES`, `en-US`, `es-ES` sin duplicados |
| `nxlocale set es-ES` (admin) | Cambia sistema, recarga, mensajes en español |
| `nxlocale set` (no-admin, usuario) | Cambia solo el usuario; el sistema no cambia |
| `neocfg` módulo Locale | Muestra datos reales; no “pending” |
| `datetime` | Fecha/hora según `Format`, no `DD/MM/YY` fijo |
| Falta `es-ES/neoshell.nlt` | Cae a `es`/`en-US`; no rompe |
| Pack incompleto | Las claves ausentes usan fallback; el resto funciona |
| Firma inválida | Rechazo controlado si la política lo exige |
| Cambio de locale en caliente | La caché se invalida; no quedan textos viejos |

### 13.6 Pruebas de rendimiento

- Tiempo de carga/parseo de un catálogo de 8 KiB.
- 10.000 `tr()` y 10.000 formateos; comparar con el runtime actual.
- Memoria: `.bss` del binario, high-water de la NXL, slots.
- Estrés de concurrencia: dos threads con contextos separados; sin corrupción.

### 13.7 Cobertura y CI

- `scripts/check-i18n.sh` se extiende para validar perfiles y reglas.
- `nltc --check-coverage` sigue siendo obligatorio para los 3 locales.
- Añadir un “locale sintético” de pruebas con casos límite (no se despliega).
- CI puede compilar y ejecutar tests host; no publica artefactos ni arranca VMs
  (regla del repositorio).

---

## 14. Plan incremental de implementación

Cada fase es independiente, con criterios de aceptación y rollback. No se
empieza la siguiente sin revisar la anterior.

### Fase 0 — Auditoría y especificación (este documento)

- **Prerrequisitos:** ninguno.
- **Alcance:** auditoría, diseño, decisiones, riesgos.
- **Entregable:** `docs/design/i18n-nxl-design.md` + actualización de
  `docs/README.md`.
- **Aceptación:** revisión y aprobación; issues creadas/referenciadas.
- **Rollback:** revertir el commit de documentación.
- **No hace:** código, kernel, syscalls.

### Fase 1 — ABI, esqueleto de la NXL y cliente

- **Prerrequisitos:** ninguno (hay slot libre).
- **Alcance:**
  - `libi18n-abi` con tipos y asserts de layout.
  - `libi18n-nxl` con `tag_parse`, `catalog_open`, `catalog_info`,
    `catalog_get`, `capabilities`.
  - `libi18n` mínimo: carga perezosa, `Context`, errores, `tr`.
  - Carga vía `libneodos::loadlib`/`library_path("i18n")`.
  - Fallback a `libneodos::i18n` si la NXL no está.
- **Archivos:** `libi18n-abi/`, `libi18n-nxl/`, `libi18n/`,
  `libneodos/src/nxl.rs` (ruta), `neodev/src/build.rs` (nombre `i18n.nxl`).
- **Aceptación:** un test Ring 3 carga `i18n.nxl`, valida la tabla y traduce un
  mensaje de prueba; ABI freeze; sin `.data`/`.bss` mutable.
- **Tests:** host ABI + kernel load + QEMU mínimo.
- **Riesgo:** tamaño de la NXL; medir antes de continuar.
- **Estado:** implementado (#882). `libi18n-abi`, `libi18n-nxl`, `libi18n`
  (carga perezosa, `Context`, `tr`, fallback) y sonda Ring 3 `I18NTEST`.
  Limitación de la fase 1: `catalog_open` acepta NLTv3 sin comprimir y UTF-8;
  las tablas comprimidas/UTF-16 necesitan los buffers de decodificación del
  `Context` y se abordan en la fase 3.

### Fase 2a — Modelo de locale y preferencias del sistema (sin usuario)

- **Prerrequisitos:** fase 1; política Cm para escritura admin de `Locale`
  (para la parte de escritura).
- **Alcance:**
  - `Locale`/`Tag` canónico, cadena de fallback, `Language`/`Format`.
  - Lectura del sistema; locale explícito por llamada.
  - `nxlocale current/list/region` sobre `libi18n`.
  - Escritura admin del sistema con validación.
- **Aceptación:** `nxlocale` lista y cambia el sistema; no-admin no puede
  cambiarlo (una vez aplicada la ACL); `Format` se respeta.
- **Tests:** unitarios de tags/fallback; QEMU de `nxlocale`; negativo de
  permisos.
- **Estado:** implementado (#883). `libi18n::locale` (Tag/Locale, cadena de
  fallback), `libi18n::system` (lectura/escritura de `Language`/`Format`),
  `nxlocale current/list/region/set` sobre el cliente y ACL de Cm: lectura
  pública, escritura solo SYSTEM/Administrators. QEMU: usuario denegado con
  `EPERM`, admin escribe y relee, kernel suite 1127.

### Fase 2b — Locale por usuario

- **Prerrequisitos:** hive `\Registry\User\<SID>` montado, ACL por SID, ciclo de
  vida en logon/logoff.
- **Alcance:**
  - Lectura/escritura del locale del usuario actual.
  - Herencia sistema → usuario.
  - `nxlocale set --user`, `neocfg` ámbito usuario.
- **Aceptación:** usuario A cambia su locale sin afectar a B ni al sistema;
  pruebas negativas cruzadas.
- **Rollback:** deshabilitar el ámbito usuario; el sistema sigue funcionando.
- **Bloqueo:** sin hive/ACL no se implementa; no se simula en userland.
- **Estado:** implementado (#884). `USER.hiv` montado en `\Registry\User`;
  `libneodos::i18n::user` lee/escribe `Language`/`Format` con `Locale` legacy,
  herencia sistema → usuario, `set_user_locale_with_format` y
  `clear_user_locale`; precedencia app → usuario → sistema (`i18n_load`).
  `nxlocale set --user|--system|--app`, `clear`, `validate` y origen visible;
  NeoCfg `LocaleOps` con ámbito System/User y `c` para borrar la preferencia.
  El catálogo puede ir embebido en el NXE (`embed_catalogs!`) con el VFS como
  fallback para packs. Evidencia: `USERLOCALE`, `NXLOCALE`, QEMU 1/2/4.

### Fase 3 — Traducciones, contextos y pluralización

- **Prerrequisitos:** fase 1; perfil de locale mínimo con reglas de plural.
- **Alcance:**
  - `catalog_get_plural`, `message_format` con argumentos tipados.
  - Reglas CLDR en bytecode; `nltc` las genera y valida.
  - Contextos en claves; IDs reservados.
  - Migrar una app piloto (`nxlocale` o `ver`).
- **Aceptación:** vectores CLDR pasan para los 3 locales + fr/ru/pl/ar;
  la app piloto no tiene strings hardcodeados; fallback por clave.
- **Tests:** unitarios de plural/mensajes; QEMU de la app piloto.
- **Riesgo:** bytecode mal validado; límites estrictos y fuzz.

### Fase 4 — Formatos regionales

- **Prerrequisitos:** fase 3 (perfil); `libtimezone` para fechas locales si se
  quieren zonas, aunque la v1 puede recibir hora civil.
- **Alcance:**
  - Bloque regional v2: números, moneda, porcentaje, fechas, horas, unidades.
  - `format_number/currency/percent/date/time/unit`.
  - `datetime` usa `libi18n`; `nxlocale region` muestra datos reales.
  - Perfiles `en-US`, `es-ES`, `ca-ES`.
- **Aceptación:** `datetime` respeta `Format`; moneda y porcentajes correctos;
  fechas con nombres de mes/día y comillas; no se duplica TZ.
- **Tests:** vectores CLDR; QEMU de `datetime`/`nxlocale region`.
- **Estado (parcial, #886):** `format_number/currency/percent/date/time/unit`
  sobre el bloque regional v1 (separadores, agrupación, símbolo/posición,
  patrones y 12/24h) con `libi18n-core` y tests host en/es/ca. `datetime` usa
  el perfil regional de su catálogo (`/SELFTEST` en QEMU) y `nxlocale region`
  muestra número/fecha reales. Perfiles en-US/es-ES/ca-ES añadidos a
  `datetime.toml`/`nxlocale.toml`. Añadido el **bloque v2 TLV** (Number,
  Currency, Date, Time con CRC32 por bloque) con nombres largos/cortos de mes
  y día, comillas en patrones (`'de'`) y `format_date_weekday`; v1 sigue
  leyéndose. `datetime` usa el motor a través de la fachada. Pendiente:
  decimales por moneda ISO 4217 y nombres de era/otros calendarios.
- **Riesgo:** alcance de unidades; limitar a un conjunto acordado.

### Fase 5 — Packs de idioma independientes

- **Prerrequisitos:** fase 4; VFS con replace/fsync si se promete atomicidad.
- **Alcance:**
  - Manifiesto `locale-pack.toml`, `neolocale pack/verify/install`.
  - Reparto `<locale>/<lang>`; validación CRC/firma.
  - Instalación/eliminación sin tocar la NXL; modo offline.
  - Integración opcional con `.nxp`/NeoDOS Update.
- **Aceptación:** instalar/eliminar un locale sin recompilar; el runtime lo
  detecta; un pack corrupto se rechaza; el sistema sigue arrancando si falta.
- **Estado (parcial, #887):** manifiesto `locale-pack.toml` (subconjunto TOML
  estricto) en `libi18n-pack`, con builder, parser, validación de rutas
  (`<tag>/<app>.nlt`, sin `..`/absolutas), CRC32 por archivo y verificación del
  header NLT. `neolocale pack/verify/install` empaqueta un directorio,
  verifica CRCs e instala en `<root>/NeoDOS/System/Globalization`. Sonda Ring 3
  `PACKTEST`: round-trip de dos catálogos, instalación y relectura, corrupción
  y traversal. Firma Ed25519 opcional del manifiesto (verificada por el
  instalador/host; Ring 3 valida el formato y rechaza firmas mal formadas),
  rutas `<locale>/` y `<lang>/` en el mismo pack, e `uninstall` en `neolocale`.
- **Tests:** host de manifiesto; QEMU de instalación; corrupción.
- **Riesgo:** atomicidad del VFS; documentar y no prometer de más.

### Fase 6 — Integración y migración

- **Prerrequisitos:** fases 2a/2b, 3, 4, 5.
- **Alcance:**
  - `libneocfg`/`neocfg` Locale real (sistema/usuario).
  - `nxlocale` completo (`set --system|--user|--app`, `validate`).
  - Migrar `neoshell`, `datetime`, `ver`, `neocfg` y apps core.
  - Fachada `libneodos::i18n` delegando en `libi18n`; marcar APIs antiguas
    como deprecated.
  - Eliminar la búsqueda global por ID y el estado estático duplicado.
- **Aceptación:** no quedan strings visibles hardcodeados en las apps
  migradas; `check-i18n.sh` pasa; no hay regresiones de formato; el locale por
  usuario funciona.
- **Tests:** suite completa + QEMU 1/2/4 vCPU para concurrencia de contextos.
- **Rollback:** la fachada legacy sigue disponible durante la migración.
- **Estado (parcial, #888):** `libi18n` ya no depende de `libneodos`; el
  facade registra el loader NXL y guarda cada catálogo como NLTv3 canónico
  (sin arrays duplicados de versión/entradas/idioma/región). Lookups,
  plurales y región pasan por el motor, con fallback local si la NXL falta.
  `libneodos::i18n::system` asume las preferencias del sistema. Los IDs dejan
  de buscarse globalmente: `i18n_load(app)` fija el catálogo activo y
  lookups/plurales/región solo consultan ese catálogo; número/moneda/fecha/hora
  usan `Catalog::format_*` cuando hay perfil regional. QEMU: apps y shell
  siguen traduciendo (`PRUEBA_CMDTEST_COMPLETADA`), el motor se carga por
  proceso y la sonda comprueba el cambio de app y que un ID ajeno no es
  visible. Pendiente: retirar los formateadores de fallback sin región (deuda
  menor).

- **Estado (fase 6, #888): implementada.** 58 apps × 3 locales con claves
  punteadas y `key_id`; 12 apps que no tenían i18n recibieron catálogo (las
  herramientas de test conservan sus marcadores en inglés). `nxlocale`
  completo (`set --system|--user|--app`, `clear`, `validate`, origen) y NeoCfg
  con ámbito System/User. Catálogos embebidos en el NXE
  (`embed_catalogs!`) y `pack_locale_catalogs = false` en la imagen; el VFS
  queda como fallback para packs. `check-i18n.sh` valida cobertura, IDs,
  bindings simbólicos y keymap. Evidencia: host tests de
  `libi18n*`/`libneocfg`/`nltc` y QEMU 1/2/4 con kernel 1131 + command +
  shell. Firmas NLT opt-in (`i18n-require-signed` + `NLT_PUBLIC_KEY`, #582)
  hasta que el sistema esté preparado para su coste.

### Dependencias entre fases

```text
F0 ──► F1 ──► F2a ──► F3 ──► F4 ──► F5 ──► F6
              │                 ▲
              └──► F2b ─────────┘
                   (hive/ACL)
```

F2b puede ejecutarse en paralelo a F3/F4 si el hive/ACL está listo. F5 no
bloquea F6 para los 3 locales de la imagen; sí para instalar idiomas nuevos.

---

## 15. Riesgos y decisiones pendientes

### 15.1 Riesgos

| # | Riesgo | Prob. | Impacto | Mitigación |
| --- | --- | --- | --- | --- |
| R1 | Estado mutable en la NXL se filtra entre procesos | Alta si se ignora | Crítico | Motor sin estado; prohibir `.data`/`.bss`; assert de build |
| R2 | No hay aislamiento de memoria entre procesos | Alta (estado actual) | Alto | Documentar; no prometer seguridad; kernel fuera de alcance |
| R3 | Cm no autoriza escrituras de `Locale` | Alta | Alto | Añadir ACL en Cm antes de fase 2; pruebas negativas |
| R4 | Hive de usuario no montado | Alta | Alto | Fase 2b bloqueada; montar/hive/ACL |
| R5 | Slots NXL agotados | Media | Medio | 5/8 usados; no un NXL por idioma; medir |
| R6 | ABI sin negociación | Alta | Medio | Chequeo exacto + fallback legacy; proponer mejora del loader |
| R7 | Reparto NE2 `<locale>/<lang>` olvidado | Media | Alto | Instalador y runtime prueban ambos; tests |
| R8 | Extensión NLT rompe compatibilidad | Media | Alto | Bloque regional v2 con versión; parser v1 ignora; tests |
| R9 | Reglas de plural mal generadas | Media | Alto | Vectores CLDR; revisión de datos; fuzz |
| R10 | Tamaño de la NXL > slot | Baja | Alto | Medir fase 1; reducir alcance (unidades a datos) |
| R11 | Caché por proceso duplica memoria | Media | Bajo | 4 catálogos + 1 perfil; ~56 KiB; medir |
| R12 | Concurrencia de contexto | Media | Medio | Contexto `!Sync`; un contexto por thread |
| R13 | Firmas no gestionadas | Alta | Medio | Opcional en dev; release con política; #582 |
| R14 | Licencia CLDR | Baja | Medio | Incluir NOTICE; cumplir Unicode License |
| R15 | Documentación desactualizada | Alta | Medio | Actualizar `nlt.md`, `nxe-ecosystem.md`, `overview.md` en la fase correspondiente |
| R16 | Dependencia circular libneodos/libi18n | Media | Medio | `libi18n` depende de `libneodos`; nunca al revés; fachada en libneodos solo si es unidireccional |
| R17 | Atomicidad de instalación | Media | Medio | Staging + validación; no prometer replace atómico sin VFS |

### 15.2 Decisiones (ADR) — aceptadas

| # | Decisión | Opciones | Recomendación |
| --- | --- | --- | --- |
| D1 | ¿NLTv4 o bloque regional v2? | v4 con directorio de bloques / v2 TLV | **v2 TLV** para v1; v4 solo si aparecen más bloques |
| D2 | ¿Quién lee los ficheros? | NXL / libi18n | **libi18n**; NXL puro |
| D3 | ¿Caché compartida? | NXL global / por proceso | **Por proceso**; compartida requiere sync seguro |
| D4 | Ámbito por usuario | Hive por SID / hive USERS / fichero | **Hive por SID** si MAX_HIVES lo permite; si no, USERS con subclaves |
| D5 | Precedencia app/usuario | App > usuario / usuario > app | **Explícito > app > usuario > sistema**; app solo opt-in |
| D6 | ¿Plural ordinal en v1? | Sí / No | **No**; dejar el dato preparado |
| D7 | Alcance de unidades | Mínimo / amplio | **Mínimo acordado** (bytes, tiempo, longitud, masa, temperatura) |
| D8 | ¿`Format` separado de `Language`? | Sí / No | **Sí**; es un requisito real (interfaz vs datos) |
| D9 | ¿Mantener `libneodos::i18n`? | Eliminar / fachada | **Fachada** durante la migración; deprecated después |
| D10 | ¿Firma obligatoria? | Sí / No / por imagen | **Por imagen**; dev sin firma, release con firma |
| D11 | ¿Idioma por app persistente? | Sí / No | **Opt-in**, solo si una app lo justifica |
| D12 | ¿Enumerar locales o manifiesto? | Scan / índice | **Scan acotado** en v1; índice si crece |

Todas las decisiones D1–D12 quedan **aceptadas** para la implementación. El
contrato ABI confirmado es `libi18n-abi` v1: tabla *version-first* con
`version == 1` y `struct_size >= I18N_ABI_MIN_SIZE`, funciones append-only,
fallback temporal a `libneodos::i18n` si la NXL falta o no es compatible.

### 15.3 Bloqueos explícitos

1. **ACL de Cm** para `\Control\Locale` y hives de usuario.
2. **Montaje y ciclo de vida** de `\Registry\User\<SID>`.
3. **`libtimezone`** para conversión local precisa (no para formateo básico).
4. **VFS replace/fsync** para instalación atómica de packs.
5. **Gestión de claves** para firmas obligatorias en release.

Ninguno de estos bloqueos impide la fase 1 (motor/ABI) ni la fase 2a (lectura
del sistema y locale explícito).

---

## 16. Resumen ejecutivo

### Arquitectura recomendada

`i18n.nxl` es un **motor de internacionalización sin estado** que se carga una
vez y se comparte entre procesos. No guarda catálogos, preferencias ni buffers:
recibe bytes, descriptores y buffers del llamante. `libi18n`, una crate estática
fina, es quien carga los NLT/perfiles bajo demanda, mantiene una caché acotada
por proceso (~56 KiB), lee/escribe preferencias a través de `libneodos`/Cm y
ofrece una API Rust segura. El Registry sigue siendo la fuente de verdad; el
kernel aplica permisos. `libtimezone` (futuro) hace la conversión local; la NXL
solo formatea fecha/hora civil.

Se reutiliza NLTv3: catálogos de app + un perfil de locale con bloque regional
v2 (TLV) para números, fechas, moneda, unidades y reglas de plural CLDR en
bytecode. No se crea un formato binario nuevo en la v1.

### Decisiones tomadas

- Motor sin estado; prohibido `.data`/`.bss` mutable en la NXL.
- Carga/caché en `libi18n`, no en la NXL.
- NLTv3 + perfil regional v2; sin NLTv4 por ahora.
- Plurales data-driven desde CLDR, no `match` hardcodeado.
- Idioma y formato regional separados.
- Precedencia: explícito > app > usuario > sistema > `en-US`.
- La NXL no escribe preferencias; `libi18n` valida y Cm autoriza.
- ABI version-first con `version` + `struct_size`; funciones append-only.
- Sin syscalls nuevas; sin cambios de kernel en este diseño.

### Problemas detectados

1. El runtime actual busca IDs en todas las tablas: colisión entre apps.
2. Las reglas de plural son incorrectas para catalán, francés, ruso, polaco,
   checo y árabe en casos CLDR documentados.
3. No hay bloques `[region]` desplegados; `datetime` no usa los formateadores.
4. La ruta de locale de la documentación (`C:\System\Locale`) no coincide con
   el código (`C:\NeoDOS\System\Globalization`).
5. El reparto NE2 `<locale>/<lang>` no está documentado en `nlt.md`.
6. `libneodos::i18n` usa ~88 KiB de `.bss` por binario y estado global.
7. Cm no protege `\Control\Locale`: cualquier proceso puede cambiar el idioma
   del sistema.
8. El hive de usuario no está montado; #92 sigue abierto.
9. No existe `libtimezone`; la conversión local es básica y futura.
10. Las firmas NLT están desactivadas por defecto.
11. La NXL no tiene unload/refcount ni negociación ABI; el diseño debe convivir
    con ello.
12. La región NXL es compartida y escribible; el estado global sería un riesgo
    de aislamiento.

### Documentos creados

- `docs/design/i18n-nxl-design.md` (este documento).
- Actualización de `docs/README.md` para enlazarlo.

### Próximo paso

Diseño revisado y aprobado. Implementación desglosada en:

- #882 — fase 1: ABI, esqueleto de `i18n.nxl` y cliente.
- #883 — fase 2a: modelo de locale y preferencias del sistema.
- #884 — fase 2b: locale por usuario (hive/ACL).
- #885 — fase 3: traducciones, contextos y pluralización.
- #886 — fase 4: formatos regionales.
- #887 — fase 5: packs de idioma independientes.
- #888 — fase 6: integración y migración.

El primer entregable (`libi18n-abi`) ya está en el repositorio con tests de
layout y compatibilidad.
