package com.tyranor.runtime.livemaker;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.nio.ByteBuffer;
import java.nio.channels.FileChannel;
import java.nio.charset.StandardCharsets;
import java.nio.file.FileAlreadyExistsException;
import java.nio.file.Files;
import java.nio.file.LinkOption;
import java.nio.file.NoSuchFileException;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;
import java.nio.file.StandardOpenOption;
import java.nio.file.attribute.BasicFileAttributes;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.Objects;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;
import org.json.JSONTokener;

/**
 * Per-game replay checkpoints for the runtime's deterministic input model.
 *
 * <p>Format 3 adds the timed-frame index and a stronger scene identity. Version 1 and 2 files
 * are still readable; they predate timed-frame bookkeeping, so they resume the current scene's
 * timed sequence from index 0 instead of skipping it. The archive digest is cached per store
 * instance by member identity (canonical path, size, mtime, inode) because hashing a large
 * game takes seconds on a phone.
 *
 * <p>Manual verification (this build has no JVM test harness): compile this file and
 * {@code InputHistory.java} against an {@code org.json} jar plus the desktop JDK, then exercise
 * save/read round trips, v1/v2 fixtures, oversized writes, a truncated file, and modifying
 * {@code game.dat} between a save and a read to observe a fresh digest. The same checks run
 * end to end through the emulator save/load menu.
 */
final class CheckpointStore {
    static final int SLOTS = 3;
    static final int FORMAT = 4;
    private static final int LEGACY_MAX_FILE_BYTES = InputHistory.MAX_BYTES + 1024;
    private static final int MAX_FILE_BYTES = 8 * 1024 * 1024;
    private static final int MAX_TIMED_INDEX = 1_000_000;
    private final File game;
    private final Path directory;
    /** Digest of the current game members plus the stamps it was computed from. */
    private ArchiveHash archive;

    CheckpointStore(File game) {
        this.game = game;
        this.directory = game.toPath().resolve("livemaker-saves");
    }

    static final class Checkpoint {
        final InputHistory inputs;
        final byte[] snapshot;
        final String sceneHash;
        final int version;
        final int timedIndex;

        Checkpoint(InputHistory inputs, byte[] snapshot, String sceneHash, int version, int timedIndex) {
            this.inputs = inputs;
            this.snapshot = snapshot;
            this.sceneHash = sceneHash;
            this.version = version;
            this.timedIndex = timedIndex;
        }

        boolean legacy() {
            return version == 1;
        }

        boolean isSnapshot() {
            return snapshot != null;
        }
    }

    private Path path(int slot) throws IOException {
        if (slot < 1 || slot > SLOTS) throw new IOException("Unknown checkpoint slot");
        return directory.resolve("slot-" + slot + ".json");
    }

    private boolean directoryExists() throws IOException {
        try {
            if (Files.readAttributes(directory, BasicFileAttributes.class,
                    LinkOption.NOFOLLOW_LINKS).isDirectory()) return true;
            throw new IOException("Invalid checkpoint directory");
        } catch (NoSuchFileException missing) {
            return false;
        }
    }

    long[] slots() throws IOException {
        long[] dates = new long[SLOTS];
        if (!directoryExists()) return dates;
        for (int slot = 1; slot <= SLOTS; slot++) {
            try {
                BasicFileAttributes attrs = Files.readAttributes(path(slot),
                        BasicFileAttributes.class, LinkOption.NOFOLLOW_LINKS);
                if (!attrs.isRegularFile()) throw new IOException("Invalid checkpoint file");
                dates[slot - 1] = Math.max(1, attrs.lastModifiedTime().toMillis());
            } catch (NoSuchFileException missing) {
                // An unused slot has no file.
            }
        }
        return dates;
    }

    void saveSnapshot(int slot, byte[] snapshotJson, String sceneHash, int timedIndex)
            throws IOException, JSONException {
        if (timedIndex < 0 || timedIndex > MAX_TIMED_INDEX) {
            throw new IOException("Invalid timed frame index");
        }
        if (sceneHash == null || !sceneHash.matches("[0-9a-f]{64}")) {
            throw new IOException("Invalid scene hash");
        }
        if (snapshotJson == null || snapshotJson.length < 2
                || snapshotJson[0] != '{' || snapshotJson[snapshotJson.length - 1] != '}') {
            throw new IOException("Invalid VM snapshot");
        }
        JSONObject header = new JSONObject();
        header.put("version", FORMAT);
        header.put("archive", archiveHash());
        header.put("scene", sceneHash);
        header.put("timed_index", timedIndex);
        String prefix = header.toString();
        byte[] head = (prefix.substring(0, prefix.length() - 1) + ",\"snapshot\":")
                .getBytes(StandardCharsets.UTF_8);
        int totalLength = head.length + snapshotJson.length + 1;
        if (totalLength > MAX_FILE_BYTES) throw new IOException("Oversized checkpoint");
        ByteArrayOutputStream out = new ByteArrayOutputStream(totalLength);
        out.write(head);
        out.write(snapshotJson);
        out.write('}');
        writeAtomic(slot, out.toByteArray());
    }

    void save(int slot, InputHistory inputs, String sceneHash, int timedIndex)
            throws IOException, JSONException {
        if (timedIndex < 0 || timedIndex > MAX_TIMED_INDEX) {
            throw new IOException("Invalid timed frame index");
        }
        if (sceneHash == null || !sceneHash.matches("[0-9a-f]{64}")) {
            throw new IOException("Invalid scene hash");
        }
        JSONObject json = new JSONObject();
        json.put("version", 3);
        json.put("archive", archiveHash());
        json.put("scene", sceneHash);
        json.put("inputs", inputs.toJson());
        json.put("timed_index", timedIndex);
        byte[] data = json.toString().getBytes(StandardCharsets.UTF_8);
        // Reads already cap at LEGACY_MAX_FILE_BYTES; reject an oversized write before touching disk
        // so a checkpoint can never become unreadable by its own writer.
        if (data.length > LEGACY_MAX_FILE_BYTES) throw new IOException("Oversized checkpoint");
        writeAtomic(slot, data);
    }

    private void writeAtomic(int slot, byte[] data) throws IOException {
        if (!directoryExists()) {
            try {
                Files.createDirectory(directory);
            } catch (FileAlreadyExistsException concurrent) {
                if (!directoryExists()) throw concurrent;
            }
        }
        Path target = path(slot);
        Path temporary = Files.createTempFile(directory, ".checkpoint-", ".tmp");
        try {
            try (FileChannel channel = FileChannel.open(temporary, StandardOpenOption.WRITE,
                    LinkOption.NOFOLLOW_LINKS)) {
                ByteBuffer bytes = ByteBuffer.wrap(data);
                while (bytes.hasRemaining()) channel.write(bytes);
                channel.force(true);
            }
            Files.move(temporary, target, StandardCopyOption.ATOMIC_MOVE,
                    StandardCopyOption.REPLACE_EXISTING);
        } finally {
            Files.deleteIfExists(temporary);
        }
    }

    Checkpoint read(int slot) throws IOException, JSONException {
        if (!directoryExists()) throw new IOException("Missing checkpoint directory");
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        try (InputStream in = Files.newInputStream(path(slot), LinkOption.NOFOLLOW_LINKS)) {
            byte[] block = new byte[8192];
            for (int n; (n = in.read(block)) != -1;) {
                if (n > MAX_FILE_BYTES - bytes.size()) throw new IOException("Oversized checkpoint");
                bytes.write(block, 0, n);
            }
        }
        JSONTokener tokenizer = new JSONTokener(StandardCharsets.UTF_8.newDecoder()
                .decode(ByteBuffer.wrap(bytes.toByteArray())).toString());
        Object value = tokenizer.nextValue();
        if (!(value instanceof JSONObject) || tokenizer.nextClean() != 0 || tokenizer.more()) {
            throw new IOException("Invalid checkpoint");
        }
        JSONObject json = (JSONObject) value;
        Object versionValue = json.opt("version");
        int version;
        if (Integer.valueOf(1).equals(versionValue)) {
            version = 1;
        } else if (Integer.valueOf(2).equals(versionValue)) {
            version = 2;
        } else if (Integer.valueOf(3).equals(versionValue)) {
            version = 3;
        } else if (Integer.valueOf(FORMAT).equals(versionValue)) {
            version = FORMAT;
        } else {
            throw new IOException("Unknown checkpoint format");
        }
        Object archive = json.opt("archive");
        Object scene = json.opt("scene");
        int timedIndex = 0;
        if (version >= 3) {
            if (json.length() != 5) throw new IOException("Invalid checkpoint members");
            Object timed = json.opt("timed_index");
            if (!(timed instanceof Integer) || (Integer) timed < 0
                    || (Integer) timed > MAX_TIMED_INDEX) {
                throw new IOException("Invalid timed frame index");
            }
            timedIndex = (Integer) timed;
        } else if (json.length() != 4) {
            throw new IOException("Invalid checkpoint members");
        }
        if (!(archive instanceof String) || !(scene instanceof String)
                || !((String) scene).matches("[0-9a-f]{64}")) {
            throw new IOException("Invalid checkpoint members");
        }
        if (version == FORMAT) {
            JSONObject snapshot = json.optJSONObject("snapshot");
            if (snapshot == null) throw new IOException("Invalid checkpoint snapshot");
            if (!archiveHash().equals(archive)) throw new IOException("Archive has changed");
            return new Checkpoint(null, snapshot.toString().getBytes(StandardCharsets.UTF_8),
                    (String) scene, version, timedIndex);
        }
        if (bytes.size() > LEGACY_MAX_FILE_BYTES) throw new IOException("Oversized checkpoint");
        JSONArray actions = json.optJSONArray("inputs");
        if (actions == null) throw new IOException("Invalid checkpoint members");
        // Version 1 stored bare integer actions; versions 2 and 3 may also carry text/slider input.
        InputHistory history = InputHistory.decode(actions, version == 1);
        if (!archiveHash().equals(archive)) throw new IOException("Archive has changed");
        return new Checkpoint(history, null, (String) scene, version, timedIndex);
    }

    /**
     * Identity of one game member: canonical path, size, mtime, and inode when available.
     * Same-size, same-mtime replacements on a different inode are still caught.
     */
    private static final class Stamp {
        final Path path;
        final long size;
        final long modified;
        final Object key;

        private Stamp(Path path, long size, long modified, Object key) {
            this.path = path;
            this.size = size;
            this.modified = modified;
            this.key = key;
        }

        static Stamp read(Path member) throws IOException {
            Path path = member.toRealPath();
            BasicFileAttributes info = Files.readAttributes(path, BasicFileAttributes.class,
                    LinkOption.NOFOLLOW_LINKS);
            if (!info.isRegularFile()) throw new IOException("Invalid game file");
            return new Stamp(path, info.size(), info.lastModifiedTime().toMillis(),
                    info.fileKey());
        }

        boolean matches(Stamp other) {
            return other != null && path.equals(other.path) && size == other.size
                    && modified == other.modified && Objects.equals(key, other.key);
        }
    }

    private static final class ArchiveHash {
        final Stamp dat;
        final Stamp ext;
        final String digest;

        ArchiveHash(Stamp dat, Stamp ext, String digest) {
            this.dat = dat;
            this.ext = ext;
            this.digest = digest;
        }

        boolean matches(Stamp dat, Stamp ext) {
            if (!this.dat.matches(dat)) return false;
            return this.ext == null ? ext == null : this.ext.matches(ext);
        }
    }

    private Path member(String name, boolean required) throws IOException {
        File[] members = game.listFiles();
        if (members == null) throw new IOException("Game directory unreadable");
        File match = null;
        for (File file : members) {
            if (file.getName().equalsIgnoreCase(name)) {
                if (match != null) throw new IOException("Ambiguous game file");
                match = file;
            }
        }
        if (match == null) {
            if (required) throw new IOException("Missing " + name);
            return null;
        }
        return match.toPath();
    }

    /**
     * Digest of the current game members, cached by their identity stamps.
     * Package-private so the original save-slot store can bind its files to the
     * same game data without hashing the archive twice.
     */
    // Include semantically separate DAT and EXT files in an unambiguous order.
    synchronized String archiveHash() throws IOException {
        Path datPath = member("game.dat", true);
        Path extPath = member("game.ext", false);
        Stamp dat = Stamp.read(datPath);
        Stamp ext = extPath == null ? null : Stamp.read(extPath);
        ArchiveHash cached = archive;
        if (cached != null && cached.matches(dat, ext)) return cached.digest;
        String digest = computeArchiveHash(dat, ext);
        archive = new ArchiveHash(dat, ext, digest);
        return digest;
    }

    private static String computeArchiveHash(Stamp dat, Stamp ext) throws IOException {
        MessageDigest sum = digest();
        for (Stamp stamp : new Stamp[]{dat, ext}) {
            if (stamp == null) {
                sum.update((byte) 0);
                continue;
            }
            sum.update((byte) 1);
            sum.update(ByteBuffer.allocate(8).putLong(stamp.size).array());
            try (InputStream in = Files.newInputStream(stamp.path, LinkOption.NOFOLLOW_LINKS)) {
                byte[] block = new byte[65536];
                long length = 0;
                for (int n; (n = in.read(block)) != -1;) {
                    sum.update(block, 0, n);
                    length += n;
                }
                if (length != stamp.size) throw new IOException("Game changed during read");
            }
            // Refuse to cache a digest that may describe a mixture of two file versions.
            if (!stamp.matches(Stamp.read(stamp.path))) {
                throw new IOException("Game changed during read");
            }
        }
        return hex(sum.digest());
    }

    static String hash(String value) {
        return hex(digest().digest(value.getBytes(StandardCharsets.UTF_8)));
    }

    private static MessageDigest digest() {
        try {
            return MessageDigest.getInstance("SHA-256");
        } catch (NoSuchAlgorithmException unavailable) {
            throw new IllegalStateException(unavailable);
        }
    }

    private static String hex(byte[] value) {
        StringBuilder result = new StringBuilder(value.length * 2);
        for (byte b : value) result.append(Character.forDigit((b >>> 4) & 15, 16)).append(Character.forDigit(b & 15, 16));
        return result.toString();
    }
}
