# NeoFS v2 — Diseño

> **Formato:** `"NE2\0"` — limpio, sin retrocompatibilidad.
> **Filosofía:** Un FS para el usuario de a pie. Rápido, fiable, transparente.

---

## 1. Experiencia de Usuario (cómo se siente)

| Operación | Experiencia |
| ----------- | ------------- |
| `DIR C:\` | Instantáneo, aunque haya 10000 archivos |
| `COPY` de 500MB | Velocidad constante, sin fragmentación por extents |
| `DEL C:\Proyecto\*.*` | Instantáneo — solo borra una entrada del árbol |
| `RD C:\Proyecto` | Borra todo el subárbol aunque tenga archivos |
| `TYPE` archivo corrupto | `ERROR: INFORME.TXT daño en LBA 40824. COPY para regenerar.` |
| Corte de luz | Al arrancar el FS está idéntico (COW, no hay journal) |
| `FSCK C:` | 1 segundo — "0 errores". No escanea todo el disco |
| `SNAPSHOT LIST` | Muestra los últimos 64 estados del FS |
| `SNAPSHOT RESTORE 5` | Instantáneo — cambia la raíz del B-tree |
| Archivo de 10 bytes | 0 lecturas de disco para leerlo (inline data) |

---

## 2. Estructura en Disco

### 2.1 Mapa General

```text
LBA 0     Superblock (512B)
LBA 1     Root pointer (512B) — { root_btree_lba, version, timestamp }
LBA 2+    B-tree nodes (4KB cada uno)
          └── Nodos internos: apuntan a hijos
          └── Nodos hoja directory: DirEntry[]
          └── Nodos hoja indirectos: lista de extents (overflow)
          └── Nodos de freelist: lista de regiones libres
          └── Nodos de snapshot table: versión → raíz antigua
...       Data blocks (4KB cada uno)
```

### 2.2 Superblock (512 bytes)

```text
Offset  Size  Campo            Descripción
0       4     magic            "NE2\0"
4       4     version          Formato versión = 2
8       8     root_btree_lba   LBA del nodo raíz del B-tree del directorio raíz
16      8     root_version     Contador de versiones (se incrementa en cada escritura)
24      8     root_timestamp   Unix timestamp de la última modificación
32      8     num_blocks       Bloques totales en la partición
40      8     num_used         Bloques usados (aproximado)
48      8     num_free         Bloques libres (aproximado)
56      1     label_len        Longitud de la etiqueta del volumen (0-32)
57      32    label            Etiqueta (hasta 32 caracteres UTF-8)
89      4     flags            bit0=dirty, bit1=needs_fsck
93      8     freelist_lba     LBA de la cabeza de la free list persistida (0 = recuperar al montar)
101     8     snapshot_table_lba  LBA del nodo de tabla de snapshots (0 = vacía)
109     403   reserved         CRC32 en [0..4]; security_lba en [4..12]; next_security_id en [12..16]; root_security_id en [16..20]
```

Total: 512 bytes.

El checksum del superblock cubre los 512 bytes con el propio campo de
checksum puesto a cero (así protege también `freelist_lba`).

### 2.3 B-tree Node (4KB)

```text
Offset  Size  Campo            Descripción
0       2     node_type        0=internal, 1=leaf (2.. reservados)
2       2     num_entries      Entradas válidas en este nodo
4       4     checksum         CRC32 del payload (offset 8..4096)
8       4088  payload          Pares (key_len, key, value_len, value)
```

`serialize` valida que todas las entradas caben **antes** de escribir
`num_entries`; si no caben devuelve error y el bloque no se publica (#759).

### 2.4 Node Type 1 — Directory Node (hoja de directorio)

Cada entrada (`DirEntryV2`) = 128 bytes:

```text
Offset  Size  Campo            Descripción
0       1     name_len         Longitud del nombre en bytes (<= 48)
1       48    name             Nombre UTF-8; NAME_MAX = 48 bytes
49      16    inline_data      Primeros bytes del fichero (inline_len > 0)
65      2     mode             bits 0-4 permisos (R,W,X,S,D), bit 6=directory, bit 7=file
67      8     size             Tamaño en bytes
75      8     created          Unix timestamp
83      8     modified         Unix timestamp
91      4     checksum         CRC32 del contenido completo del fichero
95      4     inline_len       0 = no inline; > 0 = bytes válidos en inline_data
99      8     extent_lba       Primer bloque del extent (en bloques de 4096 B)
107     4     extent_count     Número de bloques del extent
111     1     padding
112     4     security_id      Id en la tabla de SecurityDescriptor (0 = default)
116     12    padding
```

`name_len > NAME_MAX` no se serializa: crear, `mkdir` o renombrar con un
nombre de más de 48 bytes devuelve `-NameTooLong` (18) y **nunca** trunca la
clave del B-tree, de modo que `readdir` devuelve exactamente el nombre que
`lookup`/`remove` pueden resolver (#759).

**Inline data:** Si el fichero cabe en 16 bytes (`inline_len > 0`), los datos
están en la entrada y no hay extents. Ficheros mayores usan `extent_lba` +
`extent_count`.

**Archivos grandes:** el kernel usa un único extent contiguo por fichero:
`extent_lba` (bloque de 4096 B) y `extent_count` bloques. La lectura se acota a
`extent_count * 4096`; una entrada con `size` mayor devuelve `IOError` en vez de
leer bloques de otro fichero (#759).

### 2.5 Node Type 2 — reservado

La implementación actual no emite nodos de tipo 2: cada fichero tiene un único
extent contiguo descrito por `DirEntryV2.extent_lba` / `extent_count`. El tipo
2 queda reservado por si en el futuro hace falta una lista de extents múltiple.

### 2.6 Node Type 3 — Free List

Cada entrada = 12 bytes:

```text
Offset  Size  Campo            Descripción
0       8     start_lba        LBA de inicio de la región libre
8       4     length           Número de bloques libres contiguos
```

Caben ~340 regiones por nodo. Si se acaba el espacio, el nodo tiene `next_lba` al final (últimos 8 bytes del payload) apuntando a otro nodo freelist.

La free list se persiste en disco **solo al formatear** (mkfs/imagen): una
cadena de nodos tipo 3 con la cabeza en `freelist_lba`. En tiempo de ejecución
la persistencia es **perezosa**: cada guardado (`save_sb`) **invalida** el
puntero (`freelist_lba = 0`) en vez de reescribir la lista (evita ~4 KB de E/S
por operación de metadatos), y los bloques de la cadena anterior se devuelven a
la lista. Al montar, si `freelist_lba != 0` (volumen intacto) se carga y valida;
si es 0, se **reconstruye** recorriendo el B-tree del directorio actual **y los
árboles de todos los snapshots**, más el nodo de la tabla de snapshots y los
bloques 0/1, marcando como libres los bloques no alcanzables. La reconstrucción
es por tanto snapshot-aware y no libera bloques referenciados por un snapshot.

El mount valida el superbloque antes de reconstruir nada (#1002): CRC32 (con el
campo de checksum a cero), geometría (`num_blocks` contra el tamaño de la
partición) y que `root_btree_lba`, `freelist_lba`, `snapshot_table_lba` y la
raíz de seguridad caigan en `[1, num_blocks)`. Un superbloque corrupto falla el
mount en vez de montar en RW y liberar bloques vivos.

Recorrer el B-tree es seguro frente a imágenes manipuladas (#986): `walk` y
`walk_lbas` mantienen un conjunto de nodos visitados y una cota de profundidad,
de modo que un nodo que se apunta a sí mismo o un ciclo A→B→A termina con
`WalkError::Cycle`/`TooDeep` en vez de desbordar la pila. `lookup` también está
acotado. `live_blocks` propaga ese error y el mount lo trata como corrupción:
rechaza montar en vez de reconstruir la free list con bloques no visitados.

La reconstrucción no tiene un tope fijo de raíces (#987): el límite es la
geometría del volumen. Si aparecen más raíces de directorio distintas que
`num_blocks`, el volumen es inconsistente y el mount falla; nunca se corta el
recorrido en silencio para luego marcar como libres los directorios restantes.

Asignación **best-fit**: se elige la región libre más pequeña que quepa y se
divide si es mayor de lo pedido. `free()` fusiona con las regiones adyacentes
izquierda/derecha.

### 2.7 Node Type 4 — Snapshot Table

Cada entrada = 24 bytes:

```text
Offset  Size  Campo            Descripción
0       8     root_btree_lba   Raíz del B-tree en ese snapshot
8       8     timestamp        Cuándo se creó
16      8     generation       Número de generación monótono (id estable)
```

Caben ~170 entradas por nodo. Máximo 64 snapshots (anillo circular). El `id` que
usa la API es la **generación** (no se reutiliza al borrar/expulsar).

La tabla **se persiste en disco** como un único nodo tipo 4: `save_sb` la
escribe en un bloque **nuevo** (COW), guarda su LBA en `snapshot_table_lba` y
libera el bloque anterior solo después de publicar el superbloque. Un corte
nunca deja el puntero apuntando a una tabla a medio escribir. La tabla vacía se
representa con `snapshot_table_lba = 0` (no ocupa bloque). Al montar se carga si
el puntero es distinto de cero; si el bloque no deserializa (tipo de nodo o CRC
inválidos) el montaje **falla** en vez de sustituirlo por una tabla vacía, que
perdería los snapshots y reutilizaría sus bloques.

---

## 3. Operaciones del Sistema de Archivos

### 3.1 Leer archivo

```text
path = "C:\DOCS\INFORME.TXT"
1. Cargar superblock → root_btree_lba
2. Recorrer B-tree: por cada componente, buscar en nodo directory
   "C:" → lookup en directorio raíz → nodo de "DOCS"
   "DOCS" → lookup en nodo "DOCS" → nodo de "INFORME.TXT"
3. Leer DirEntry de INFORME.TXT
4. Calcular CRC32 de los datos
5. Si checksum no coincide → devolver error específico (con LBA)
6. Si inline_len > 0 → devolver inline_data[0..inline_len]
7. Si extent_lba != 0 → leer `extent_count` bloques; si `size` excede
   `extent_count * 4096`, devolver IOError (#759)
```

### 3.2 Escribir archivo (COW)

```text
1. Leer DirEntry existente (o crear uno nuevo en el B-tree)
2. Alocar nuevos bloques de datos (de la freelist)
3. Escribir datos en los nuevos bloques y **volcarlos al dispositivo**
   (`PageCache::flush_range` sobre el extent) antes de tocar metadatos
4. Calcular CRC32 de los datos (de cualquier tamaño, leyendo por bloques)
5. Crear nuevo DirEntry con nuevos extents (o inline)
6. Insertar nuevo DirEntry en el B-tree (COW: nuevos nodos hasta la raíz)
7. Nuevo root_btree_lba → escribir en superblock
8. root_version++ en superblock
9. root_timestamp = now en superblock
10. Si version % 64 == 0 → crear snapshot automático
```

**Orden datos → metadatos (#757):** los extents se escriben y se vacían del page
cache antes de insertar el `DirEntry` y de publicar la nueva raíz. Si el sistema
se cae entre los pasos 6 y 7, el superblock sigue apuntando a la raíz vieja y el
archivo está intacto; si cae después del 7, los datos ya están en el
dispositivo. `save_sb` propaga el error de escritura del sector 0 y de la tabla
de snapshots (antes se descartaba). No hay journal ni replay.

**Huecos y bloques liberados (#1042):** los extents nuevos se zero-fillan antes
de sembrar el prefijo antiguo y los datos nuevos. Un `write` más allá del EOF
deja ceros en el hueco y nunca expone el contenido previo de un bloque recién
asignado por la freelist (que puede venir de un fichero borrado).

**Barrera explícita:** `ObSetInfoClass::FlushFile = 63` sobre un handle de
fichero con permiso de escritura vuelca los extents sucios del inodo (NT
`FlushFileBuffers`) y después llama a `BlockDevice::flush` (FLUSH CACHE EXT en
AHCI, Flush en NVMe, BLK_T_FLUSH en virtio). `save_sb` hace lo mismo tras
publicar el superbloque, de modo que un commit con éxito sobrevive a un corte
de alimentación (#975). `neocurl` lo llama antes de cerrar la salida y
`cm_flush_key` sincroniza el hive tras escribirlo en sitio. Las páginas sucias
restantes se vacían de forma acotada con `flush_cache_if_needed`, que se
re-arma mientras quede trabajo.

**Reclamación COW:** los nodos B-tree y extents de datos reemplazados se
registran como basura y se devuelven a la free list al guardar
(`save_sb`). La reclamación solo ocurre con la tabla de snapshots vacía, ya que
un snapshot puede seguir referenciando árboles/datos antiguos; con snapshots
presentes la basura se retiene hasta `SNAPSHOT PURGE`. Los bloques 0 y 1 están
reservados y nunca se reutilizan.

**Enlace padre-hijo:** cuando cambia la raíz del B-tree de un directorio, su
`DirEntry.extent_lba` se actualiza en el árbol del directorio padre (COW) y el
cambio se propaga hacia arriba hasta la raíz (`propagate_dir_root`). Sin esto,
un subdirectorio resolvería a una raíz obsoleta tras un remontaje y reclamar el
bloque antiguo corrompería el FS.

### 3.3 Crear archivo

```text
1. Alocar inode_num (contador en superblock, sin tabla global)
2. Crear DirEntry: name, size=0, mode, created, link_count=1, checksum=0, inline_len=0
3. Insertar en el B-tree del directorio padre (COW)
4. root_version++
```

El nombre se valida antes de tocar el árbol: más de `NAME_MAX` (48) bytes
devuelve `NameTooLong` (nunca se trunca la clave).

Si el nombre ya existe como fichero, `create` lo **trunca**: publica una
entrada nueva (size 0, sin extents) conservando su `security_id` y encola los
extents antiguos en `cow_garbage` *después* de publicar la raíz, de modo que
`save_sb` los devuelve a la free list (#759). Si el nombre existe como
directorio, devuelve `AlreadyExists`.

### 3.4 Borrar archivo

```text
DEL INFORME.TXT

1. Lookup en B-tree del directorio padre
2. Si el archivo tiene bloques de datos: caminar extents, liberar bloques a freelist
3. Eliminar la entrada del B-tree (COW)
4. root_version++
```

`DEL` solo borra ficheros: si la entrada es un directorio devuelve `NotAFile`
y no toca el árbol, para no dejar huérfano todo su subárbol (#973). Libera los
bloques de datos al publicar la raíz. Es O(log n + extents).

Cuando se elimina la última entrada de un directorio, su B-tree queda vacío: la
caché del inodo pasa a `root = 0` y la entrada del padre se republica con
`extent_lba = 0` (directorio vacío). La raíz del volumen conserva una hoja vacía
para no quedarse sin árbol. Los nodos reemplazados van a `cow_garbage`. La
identidad de un directorio es `(padre, nombre)` también cuando está vacío, para
que dos resoluciones no creen dos inodos sobre el mismo árbol (#844). Un nodo
interno vacío (bloque liberado o a cero) se trata como árbol ausente en
`lookup`/`insert`/`delete`, nunca como `entries[0]`.

El inodo es el índice en `inode_cache`; al borrar un hijo se libera su slot y
`alloc_inum` reutiliza el primer hueco. Un bucle crear/borrar mantiene el `Vec`
acotado en vez de crecer ~120 B por iteración hasta agotar el heap (#1045).

### 3.5 Borrar directorio

```text
RD VACIO
1. Si la entrada es un fichero: "Not a file" (no se borra)
2. Si el directorio tiene entradas (archivos o subdirs): "Directory not empty"
3. Si está vacío: eliminar entrada del B-tree (COW), root_version++

RD /F PROYECTO  (force: borra aunque tenga contenido)
1. Lookup del nodo directory de PROYECTO
2. Caminar el subárbol recursivamente recolectando todos los LBAs de datos
3. Liberar todos los bloques de datos a freelist
4. Eliminar la entrada del B-tree (COW)
5. root_version++
```

### 3.6 Renombrar

```text
1. Validar el nombre nuevo: > NAME_MAX (48) bytes → NameTooLong
2. Lookup del DirEntry en el directorio padre
3. Si el destino existe: debe ser del mismo tipo. Un fichero destino se
   reemplaza y sus extents se encolan para reclamar; un directorio destino
   solo se reemplaza si está vacío (`DirectoryNotEmpty` en caso contrario).
   Un cambio de tipo devuelve `NotAFile` (#973).
4. Modificar el nombre en el DirEntry y encolar la raíz sustituida
5. Actualizar el B-tree (COW)
5. root_version++
```

### 3.7 Snapshot

```text
SNAPSHOT CREATE
1. Copiar (root_btree_lba, root_timestamp) a la snapshot table
2. Asignar un número de generación monótono (id) — no se reutiliza
3. Si ya hay 64, descartar el más viejo (circular)

SNAPSHOT RESTORE N
1. root_btree_lba = snapshot[N].root_btree_lba
2. root_version++
3. El FS ahora ve el árbol como estaba en el momento N

SNAPSHOT DELETE N
1. Eliminar el snapshot con generación N
2. root_version++

SNAPSHOT EXTRACT N <src> <dst>
1. Resolver <src> en el árbol del snapshot N (root_btree_lba de N)
2. Leer el fichero (inline o extents) — los bloques siguen vivos por COW
3. Crear/escribir <dst> en el árbol actual
4. Copiar el DACL del origen (`security_id` + descriptor); si el origen tiene
   DACL y no se puede leer, la extracción falla (#1043)
5. No modifica el volumen: recuperación por fichero (estilo "Versiones anteriores")

SNAPSHOT PURGE
1. Vaciar snapshot table
2. root_version++
3. Los bloques que solo referenciaban snapshots viejos se recolectan

RESTORE filtra de `cow_garbage` los bloques alcanzables desde la raíz
restaurada, de modo que un PURGE posterior no libera la raíz ni los extents que
el árbol restaurado sigue usando (#970).

Nota: RESTORE no pierde los snapshots más recientes. El FS sigue
escribiendo en el nuevo root_btree_lba. Los snapshots viejos siguen
accesibles. Solo PURGE libera espacio definitivamente.
```

### 3.8 FSCK

```text
1. Verificar magic y checksum del superblock
2. Recorrer el árbol actual y TODOS los árboles de la tabla de snapshots
   (y la tabla de seguridad) desde sus raíces
3. Verificar el CRC32 de cada nodo B-tree alcanzable
4. Validar cada DirEntry:
   - nombre <= NAME_MAX, name == clave del B-tree
   - claves estrictamente crecientes (sin duplicados/desorden)
   - inline_len <= 16 y size == inline_len para datos inline
   - size <= extent_count * 4096 para ficheros con extents
   - extents dentro del volumen
5. Detectar extents solapados y bloques reclamados dos veces dentro del
   mismo dominio (volumen actual, o cada snapshot por separado). Compartir
   COW entre un snapshot y el volumen actual es legítimo y no se reporta.
6. Reconstruir la free list como complemento de los bloques alcanzables.
7. Con --deep: leer el contenido de cada fichero y comparar su CRC32.
```

Repair conserva `snapshot_table_lba`, la raíz de la tabla de seguridad y el
resto de campos reservados del superblock; reconstruye contadores y free list
pero **no borra entradas**. Si la tabla de snapshots o un árbol de snapshot no
se puede enumerar por completo, el repair **aborta sin escribir** para no
entregar a la free list bloques que solo referencia un snapshot.

La comprobación es agnóstica al conjunto de archivos mediante el trait
`FsckTrait` (`check()` / `repair()`) definido en `src/fs/fsck/`. NeoFS v2
implementa su walker en `fsck/ne2.rs`; FAT32 implementa su propio analizador
de cadenas FAT en `fsck/fat32.rs`. El VFS enruta `FileSystem::fsck()` hacia la
implementación del volumen y el Object Manager lo expone a Ring 3 vía
`ObInfoClass::FsckStatus` (rápido), `ObInfoClass::FsckStatusDeep` (`--deep`) y
`ObSetInfoClass::FsckRepair` (payload bitfield `repair | deep << 1`), usado
por `fsck.nxe` (`/F`, `/DEEP`).

---

## 4. API

### 4.1 VFS trait (sin cambios)

```rust
trait FileSystem: Send {
    fn read(&mut self, inode: u32, offset: u64, buf: &mut [u8]) -> Result<usize, VfsError>;
    fn write(&mut self, inode: u32, offset: u64, buf: &[u8]) -> Result<usize, VfsError>;
    fn lookup(&mut self, dir_inode: u32, name: &str) -> Result<VfsNode, VfsError>;
    fn readdir(&mut self, dir_inode: u32, index: usize) -> Result<Option<DirEntry>, VfsError>;
    fn mkdir(&mut self, dir_inode: u32, name: &str) -> Result<VfsNode, VfsError>;
    fn create(&mut self, dir_inode: u32, name: &str) -> Result<VfsNode, VfsError>;
    fn stat(&mut self, inode: u32) -> Result<VfsNode, VfsError>;
    fn remove_file(&mut self, dir_inode: u32, name: &str) -> Result<(), VfsError>;
    fn remove_dir(&mut self, dir_inode: u32, name: &str) -> Result<(), VfsError>;
    fn rename(&mut self, dir_inode: u32, old_name: &str, new_name: &str) -> Result<(), VfsError>;
    fn volume_label(&self) -> Result<String, VfsError>;
    fn set_volume_label(&mut self, label: &str) -> Result<(), VfsError>;
    fn fs_type(&self) -> &'static str;
    fn total_sectors(&self) -> u64;
}
```

### 4.2 Nuevos métodos en NeoDosFs

```rust
impl NeoDosFsV2 {
    fn create_snapshot(&mut self) -> Result<u64, FsError>;
    fn list_snapshots(&self) -> Result<Vec<SnapshotInfo>, FsError>;
    fn restore_snapshot(&mut self, id: u64) -> Result<(), FsError>;
    fn purge_snapshots(&mut self) -> Result<(), FsError>;
}
```

### 4.3 Syscall nueva

#### RAX 48 — `sys_ob_snapshot`

```text
RBX = fd (handle a la raíz del FS, ej: \Global\FileSystem\C:\)
RCX = op: 0=CREATE, 1=RESTORE, 2=LIST, 3=PURGE, 4=DELETE, 5=EXTRACT
RDX = buf (para LIST: buffer de salida; para RESTORE/DELETE: snapshot_id u64;
           para EXTRACT: [id:u64][src_len:u32][dst_len:u32][src][dst])
R8  = buf_size

Returns:
  CREATE → snapshot_id (u64) o error
  RESTORE → 0 o error
  LIST → número de snapshots escritos en buf
  PURGE → 0 o error
  DELETE → 0 o error
  EXTRACT → bytes copiados o error

Errors: -Inval, -NoEnt, -Io, -NoSys (si no es NeoFS)
```

---

## 5. Permisos (NT DACL)

NeoFS no usa bits rwx de UNIX. `DirEntryV2` conserva su tamaño de 128 bytes y
guarda un `security_id: u32` en el padding (offset 112). El id referencia una
tabla persistente de `SecurityDescriptor`:

- owner SID, group SID y DACL con ACEs (`allow`/`deny`, máscara, SID);
- `security_id = 0` → descriptor por defecto (Everyone read/execute;
  SYSTEM/Administrators full);
- codec `NDSD` v1 en `security/acl.rs`, máximo 1 KiB y 32 ACEs;
- tabla en un B-tree propio; su raíz se guarda en `reserved[4..12]` del
  superblock (después del CRC) y el siguiente id en `reserved[12..16]`;
- el `security_id` de un hijo se publica reescribiendo su `DirEntry` en el
  árbol del **padre** (COW). Publicar el DACL de un directorio **no** cambia la
  raíz de su propio árbol: solo se actualiza la entrada del padre (#792). El
  volumen raíz no tiene entrada padre, así que su id vive en
  `reserved[16..20]` del superblock;
- `ObOpen`, read/write, create, delete, rename y destroy comprueban
  `SeAccessCheck`; el handle conserva la máscara concedida;
- el recorrido de directorios exige `EXECUTE` por componente.

Las imágenes antiguas tienen `security_id = 0` y usan el descriptor por defecto;
no hay cambio de tamaño ni necesidad de cambiar el image builder. Limitaciones:
los descriptores aún no se recolectan al borrar el inodo, los snapshots no
versionan la tabla de seguridad y la prueba Ring 3 depende de #767 (todo el
userland es admin).

---

## 6. NeoFS v1

NeoFS v1 (magic "NEOD") is **obsolete and has been removed**. The kernel rejects NEOD superblocks at mount time with a clear error message. NeoFS v2 (NE2) is the only native filesystem format.

---

## 7. Archivos creados/modificados

```text
neodos-kernel/src/
├── fs/
│   ├── mod.rs                          ─ módulos v2 (neodos_v2, neodos_dir, neodos_io, btree, freelist, snapshot)
│   ├── btree.rs                        ─ B-tree persistente genérico
│   ├── neodos_v2.rs                    ─ NeoDosFsV2 sobre B-tree + extents + COW
│   ├── neodos_dir.rs                   ─ Directorio B-tree (DirEntryV2)
│   ├── neodos_io.rs                    ─ Extent read/write + inline data
│   ├── freelist.rs                     ─ Free region list
│   ├── snapshot.rs                     ─ Snapshot table + GC lazy
│   ├── vfs.rs                          ─ sin cambios (trait FileSystem igual)
│   ├── neodos_fs.rs                    ─ ELIMINADO (NeoFS v1 obsoleto)
│   ├── fsck.rs                         ─ ELIMINADO (fsck v1 eliminado con v1)
│   └── journal.rs                      ─ ELIMINADO (reemplazado por COW)
├── syscall/
│   ├── mod.rs                          ─ añadir handler_ob_snapshot en SSDT (RAX 48)
│   └── ob.rs                           ─ añadir handler_ob_snapshot
└── object/
    └── types.rs                        ─ posible ObInfoClass::Snapshot
```

---

## 8. Tests (mínimos por invariante)

| Test | Invariante |
| ------ | ----------- |
| `neofs_v2_create_file` | Crear archivo → size=0, mode correcto, existe en B-tree |
| `neofs_v2_write_read_roundtrip` | Escribir datos → leer → iguales |
| `neofs_v2_cow_root_version_inc` | Escribir → root_version++ |
| `neofs_v2_cow_preserves_old_data` | Escribir, guardar root_version, escribir más, leer root vieja → datos originales |
| `neofs_v2_delete_removes_entry` | DEL → lookup falla |
| `neofs_v2_delete_frees_inode` | DEL → inode_num reusable |
| `neofs_v2_rmdir_recursive` | RD con archivos dentro → todos eliminados |
| `neofs_v2_checksum_verify` | Escribir datos, modificar byte en disco → read detecta CRC mismatch |
| `neofs_v2_inline_small_file` | Archivo <208 bytes → sin bloques de datos |
| `neofs_v2_large_file_extents` | Archivo >4KB → múltiples extents, lectura correcta |
| `neofs_v2_checksum_updated_for_large_file` | CRC32 recalculado también >64 KiB |
| `neofs_v2_extent_hole_reads_as_zero` | Hueco en extents → ceros, nunca datos de bloques liberados |
| `neofs_v2_extent_hole_offset_above_block` | Primer write por encima del bloque 0 → bloque previo a cero |
| `neofs_v2_read_rejects_size_beyond_extents` | `size > extent_count*4096` → IOError |
| `neofs_v2_rejects_names_longer_than_48_bytes` | >48 B → NameTooLong, sin truncar |
| `neofs_v2_recreate_releases_extents` | Recrear trunca y libera extents (100 veces) |
| `neofs_v2_snapshot_create_list` | Crear snapshots → listar → IDs correctos |
| `neofs_v2_snapshot_restore` | Modificar, snapshot, modificar más, restaurar → datos del snapshot |
| `neofs_v2_snapshot_table_is_cow` | Cada guardado va a un bloque nuevo; el anterior se libera tras publicar el superbloque |
| `neofs_v2_snapshot_restore_purge_preserves_live_tree` | RESTORE + PURGE no libera la raíz/extents restaurados |
| `neofs_v2_inode_cache_reuses_deleted_slots` | Crear/borrar 1000 veces reutiliza el mismo inodo y no crece la caché |
| `neofs_v2_snapshot_extract_preserves_dacl` | SNAPSHOT EXTRACT conserva la DACL del origen; un origen sin DACL no inventa una |
| `neofs_v2_commit_flushes_device` | Cada commit y `FlushFile` emiten `BlockDevice::flush` |
| `neofs_v2_survives_simulated_power_loss` | Tras commit + drop de la caché volátil y del page cache, el volumen remonta y `fsck --deep` da 0 errores |
| `test_device_volatile_cache_needs_flush` | El dispositivo de test pierde escrituras sin flush y las conserva con flush |
| `neofs_v2_corrupt_snapshot_table_refuses_mount` | Tabla corrupta → el montaje falla, no se sustituye por vacía |
| `neofs_v2_freelist_alloc_free` | Alocar bloque → usado. Liberar → libre |
| `neofs_v2_freelist_merge_adjacent` | Liberar bloques adyacentes → una región |
| `neofs_v2_freelist_survives_remount` | Free list persistida → remontar → misma lista y archivos |
| `neofs_v2_mount_rejects_superblock_crc_mismatch` | CRC del superbloque alterado → mount falla |
| `neofs_v2_mount_rejects_out_of_range_root` | `root_btree_lba` fuera de rango → mount falla |
| `neofs_v2_freelist_recovers_without_persisted_list` | `freelist_lba=0` → reconstrucción desde el B-tree al montar |
| `neofs_v2_freelist_multi_node_chain` | >340 regiones → cadena de varios nodos tipo 3 |
| `neofs_v2_fsck_clean` | FS sin errores → fsck no reporta nada |
| `neofs_v2_fsck_corrupt_btree` | Nodo B-tree corrupto → fsck lo detecta |
| `neofs_v2_fsck_detects_shared_extent` | Dos entradas comparten extent → error; repair no borra ninguna |
| `neofs_v2_fsck_rejects_size_beyond_extents` | `size > extent_count*4096` → error |
| `neofs_v2_fsck_rejects_oversized_inline` | `inline_len > 16` → error |
| `neofs_v2_fsck_detects_bad_key_order` | Claves duplicadas/desordenadas → error |
| `neofs_v2_fsck_deep_detects_bad_file_crc` | `/DEEP` lee el contenido y detecta CRC inválido |
| `neofs_v2_fsck_repair_preserves_snapshot` | snapshot + write + repair + remount → snapshot accesible |
| `neofs_v2_fsck_repair_aborts_on_corrupt_snapshot_table` | Tabla de snapshots corrupta → repair no escribe |
| `neofs_v2_dir_10k_entries` | 10000 archivos en un directorio → DIR funciona |
| `neofs_v2_rename_file` | REN → nombre viejo falla, nombre nuevo existe |
| `neofs_v2_mkdir_lookup` | MD → DIR muestra el directorio, CD entra |
| `neofs_v2_write_power_loss_safe` | Simular corte entre COW pasos → datos preservados |

### Regresiones de escritura fragmentada (#748/#751/#753/#755)

Estas pruebas existen en `neodos_v2.rs` y cubren los fallos originales:

- `neofs_v2_chunked_write_preserves_prefix` — 1024 + 367 + 100 bytes.
- `neofs_v2_chunked_writes_many_files` — el mismo patrón repetido sobre varios
  ficheros (reutilización de bloques y page cache).
- `neofs_v2_reused_blocks_do_not_leak_old_data` — crear/borrar/recrear y leer.
- `neofs_v2_fragmented_write_survives_remount` — persistencia tras remontar.
- `neofs_v2_repeated_chunked_writes_same_file` — reescrituras parciales
  repetidas y remontaje.
- `neofs_v2_chunked_write_in_multi_entry_dir` — directorio con varias entradas;
  los vecinos no se alteran.
- `neofs_v2_no_shared_blocks_between_files` — ningún rango de extents se
  solapa y la free list no marca bloques vivos como libres.

### Validación de entradas (#759)

- `neodos_dir_serialize_rejects_long_name` / `neodos_dir_name_max_roundtrip` —
  60 B falla y 48 B hace round-trip exacto; el buffer no se toca al fallar.
- `neofs_v2_rejects_names_longer_than_48_bytes` — `create`, `mkdir` y `rename`
  devuelven `NameTooLong`; el renombrado rechazado no altera la entrada.
- `neofs_v2_read_rejects_size_beyond_extents` — `size` inflado → `IOError`.
- `neofs_v2_checksum_updated_for_large_file` — CRC correcto en 70 KiB.
- `neofs_v2_recreate_releases_extents` — 100 recreaciones con
  `freelist.total_free()` estable.
- `btree_serialize_rejects_overflow` — un nodo que no cabe falla sin publicar
  `num_entries`.

Limitación: el "reinicio" se simula cerrando y remontando el volumen; no hay una
prueba de corte real a mitad de una transacción.

---

## 9. Plan de Implementación (por orden)

1. `src/fs/neofs/btree/` — B-tree: insert, lookup, delete, walk, COW clone
2. `src/fs/neofs/freelist.rs` — Free list: alloc, free, merge, save/load
3. `src/fs/neofs/snapshot.rs` — Snapshot table: create, list, restore, purge
4. `src/fs/neofs/neodos_v2.rs` — FileSystem trait impl con B-tree + extents + COW
5. `src/fs/fsck.rs` — Scrub de B-tree + checksums
6. `src/syscall/ob/` — handler_ob_snapshot (RAX 48)
7. Tests

---

*Esto es el diseño. No se ha escrito código de implementación.*
