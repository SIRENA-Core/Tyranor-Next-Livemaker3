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

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;
import org.json.JSONTokener;

/**
 * Original save-slot store backing LiveNovel's own save/load menu.
 *
 * <p>The interpreter is deterministic: a game position is fully described by the input history
 * that produced it. Each native slot therefore stores that history plus the v3 scene identity
 * and timed-frame index, exactly like the module's own {@link CheckpointStore}, but in a
 * separate {@code livemaker-saves/native/slot-<N>.json} file. The Rust runtime only reads the
 * {@code caption} member for {@code GetSaveCaption}; the remaining members are host data.
 *
 * <p>File layout (format 1):
 * <pre>
 * {
 *   "version": 1,
 *   "slot": 3,
 *   "caption": "4. 12/24 13:45 ...",
 *   "saved_at": 1730000000000,
 *   "archive": "&lt;sha-256 of game.dat/game.ext&gt;",
 *   "scene":   "&lt;64 hex scene identity&gt;",
 *   "inputs":  [ ... InputHistory actions ... ],
 *   "timed_index": 0
 * }
 * </pre>
 *
 * <p>The game's slot menu enumerates 50 rows (0-49), and the caption the script builds is
 * already prefixed with the one-based slot number and date. Writes are atomic and bounded by
 * the same size limits as module checkpoints, so a slot can never become unreadable by its own
 * writer.
 */
final class NativeSaveStore {
    /** Matches Rust's `save::MAX_SLOT` (0..=999), covering autosave slots such as 150. */
    static final int SLOTS = 1000;
    static final int FORMAT = 2;
    /** Matches the Rust caption reader's limit; longer captions are rejected, not truncated. */
    static final int MAX_CAPTION_CHARS = 4096;
    private static final int LEGACY_MAX_FILE_BYTES = InputHistory.MAX_BYTES + 16 * 1024;
    private static final int MAX_FILE_BYTES = 8 * 1024 * 1024;
    private static final int MAX_TIMED_INDEX = 1_000_000;
    private final Path directory;
    /** Shared with the module checkpoints so the archive digest is only computed once. */
    private final CheckpointStore hashes;

    NativeSaveStore(File game, CheckpointStore hashes) {
        this.directory = new File(new File(game, "livemaker-saves"), "native").toPath();
        this.hashes = hashes;
    }

    static final class Slot {
        final InputHistory inputs;
        final byte[] snapshot;
        final String sceneHash;
        final int timedIndex;
        final String caption;

        Slot(InputHistory inputs, byte[] snapshot, String sceneHash, int timedIndex, String caption) {
            this.inputs = inputs;
            this.snapshot = snapshot;
            this.sceneHash = sceneHash;
            this.timedIndex = timedIndex;
            this.caption = caption;
        }

        boolean isSnapshot() {
            return snapshot != null;
        }
    }

    private Path path(int slot) throws IOException {
        if (slot < 0 || slot >= SLOTS) throw new IOException("Unknown native save slot");
        return directory.resolve("slot-" + slot + ".json");
    }

    private boolean directoryExists() throws IOException {
        try {
            if (Files.readAttributes(directory, BasicFileAttributes.class,
                    LinkOption.NOFOLLOW_LINKS).isDirectory()) return true;
            throw new IOException("Invalid native save directory");
        } catch (NoSuchFileException missing) {
            return false;
        }
    }

    /** True when slot {@code slot} currently holds a regular file. */
    boolean exists(int slot) {
        try {
            if (!directoryExists()) return false;
            return Files.readAttributes(path(slot), BasicFileAttributes.class,
                    LinkOption.NOFOLLOW_LINKS).isRegularFile();
        } catch (IOException | RuntimeException missing) {
            return false;
        }
    }

    void saveSnapshot(int slot, String caption, byte[] snapshotJson, String sceneHash, int timedIndex)
            throws IOException, JSONException {
        if (timedIndex < 0 || timedIndex > MAX_TIMED_INDEX) {
            throw new IOException("Invalid timed frame index");
        }
        String normalizedScene = sceneHash == null ? "" : sceneHash;
        if (!normalizedScene.isEmpty() && !normalizedScene.matches("[0-9a-f]{64}")) {
            throw new IOException("Invalid scene hash");
        }
        if (caption == null) throw new IOException("Missing caption");
        if (caption.length() > MAX_CAPTION_CHARS) throw new IOException("Oversized caption");
        if (snapshotJson == null || snapshotJson.length < 2
                || snapshotJson[0] != '{' || snapshotJson[snapshotJson.length - 1] != '}') {
            throw new IOException("Invalid VM snapshot");
        }
        JSONObject header = new JSONObject();
        header.put("version", FORMAT);
        header.put("slot", slot);
        header.put("caption", caption);
        header.put("saved_at", System.currentTimeMillis());
        header.put("archive", hashes.archiveHash());
        header.put("scene", normalizedScene);
        header.put("timed_index", timedIndex);
        String prefix = header.toString();
        byte[] head = (prefix.substring(0, prefix.length() - 1) + ",\"snapshot\":")
                .getBytes(StandardCharsets.UTF_8);
        int totalLength = head.length + snapshotJson.length + 1;
        if (totalLength > MAX_FILE_BYTES) throw new IOException("Oversized native save");
        ByteArrayOutputStream out = new ByteArrayOutputStream(totalLength);
        out.write(head);
        out.write(snapshotJson);
        out.write('}');
        writeAtomic(slot, out.toByteArray());
    }

    void save(int slot, String caption, InputHistory inputs, String sceneHash, int timedIndex)
            throws IOException, JSONException {
        if (timedIndex < 0 || timedIndex > MAX_TIMED_INDEX) {
            throw new IOException("Invalid timed frame index");
        }
        if (sceneHash == null || !sceneHash.matches("[0-9a-f]{64}")) {
            throw new IOException("Invalid scene hash");
        }
        if (caption == null) throw new IOException("Missing caption");
        if (caption.length() > MAX_CAPTION_CHARS) throw new IOException("Oversized caption");
        JSONObject json = new JSONObject();
        json.put("version", 1);
        json.put("slot", slot);
        json.put("caption", caption);
        json.put("saved_at", System.currentTimeMillis());
        json.put("archive", hashes.archiveHash());
        json.put("scene", sceneHash);
        json.put("inputs", inputs.toJson());
        json.put("timed_index", timedIndex);
        byte[] data = json.toString().getBytes(StandardCharsets.UTF_8);
        if (data.length > LEGACY_MAX_FILE_BYTES) throw new IOException("Oversized native save");
        writeAtomic(slot, data);
    }

    private void writeAtomic(int slot, byte[] data) throws IOException {
        if (!directoryExists()) {
            try {
                Files.createDirectories(directory);
            } catch (FileAlreadyExistsException concurrent) {
                if (!directoryExists()) throw concurrent;
            }
        }
        Path target = path(slot);
        Path temporary = Files.createTempFile(directory, ".native-", ".tmp");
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

    Slot read(int slot) throws IOException, JSONException {
        if (!directoryExists()) throw new IOException("Missing native save directory");
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        try (InputStream in = Files.newInputStream(path(slot), LinkOption.NOFOLLOW_LINKS)) {
            byte[] block = new byte[8192];
            for (int n; (n = in.read(block)) != -1;) {
                if (n > MAX_FILE_BYTES - bytes.size()) {
                    throw new IOException("Oversized native save");
                }
                bytes.write(block, 0, n);
            }
        }
        JSONTokener tokenizer = new JSONTokener(StandardCharsets.UTF_8.newDecoder()
                .decode(ByteBuffer.wrap(bytes.toByteArray())).toString());
        Object value = tokenizer.nextValue();
        if (!(value instanceof JSONObject) || tokenizer.nextClean() != 0 || tokenizer.more()) {
            throw new IOException("Invalid native save");
        }
        JSONObject json = (JSONObject) value;
        // The slot file layout is fixed; unknown or missing members mean corruption.
        if (json.length() != 8) throw new IOException("Invalid native save members");
        Object versionValue = json.opt("version");
        int version;
        if (Integer.valueOf(1).equals(versionValue)) {
            version = 1;
        } else if (Integer.valueOf(FORMAT).equals(versionValue)) {
            version = FORMAT;
        } else {
            throw new IOException("Unknown native save format");
        }
        Object storedSlot = json.opt("slot");
        Object captionValue = json.opt("caption");
        Object savedValue = json.opt("saved_at");
        Object archive = json.opt("archive");
        Object scene = json.opt("scene");
        Object timed = json.opt("timed_index");
        if (!(storedSlot instanceof Integer) || (Integer) storedSlot != slot
                || !(captionValue instanceof String)
                || ((String) captionValue).length() > MAX_CAPTION_CHARS
                || !(savedValue instanceof Number)
                || !(archive instanceof String)
                || !(scene instanceof String)
                || !(timed instanceof Integer) || (Integer) timed < 0
                || (Integer) timed > MAX_TIMED_INDEX) {
            throw new IOException("Invalid native save members");
        }
        String sceneHash = (String) scene;
        if (version == FORMAT) {
            if (!sceneHash.isEmpty() && !sceneHash.matches("[0-9a-f]{64}")) {
                throw new IOException("Invalid native save scene hash");
            }
            JSONObject snapshot = json.optJSONObject("snapshot");
            if (snapshot == null) throw new IOException("Invalid native save snapshot");
            if (!hashes.archiveHash().equals(archive)) throw new IOException("Archive has changed");
            return new Slot(null, snapshot.toString().getBytes(StandardCharsets.UTF_8),
                    sceneHash, (Integer) timed, (String) captionValue);
        }
        if (bytes.size() > LEGACY_MAX_FILE_BYTES) throw new IOException("Oversized native save");
        JSONArray actions = json.optJSONArray("inputs");
        if (!sceneHash.matches("[0-9a-f]{64}") || actions == null) {
            throw new IOException("Invalid native save members");
        }
        InputHistory history = InputHistory.decode(actions, false);
        if (!hashes.archiveHash().equals(archive)) throw new IOException("Archive has changed");
        return new Slot(history, null, sceneHash, (Integer) timed, (String) captionValue);
    }
}
