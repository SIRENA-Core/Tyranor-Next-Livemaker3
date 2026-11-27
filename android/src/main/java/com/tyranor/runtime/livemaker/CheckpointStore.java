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

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;
import org.json.JSONTokener;

/** Per-game replay checkpoints for the runtime's deterministic input model. */
final class CheckpointStore {
    static final int SLOTS = 3;
    private static final int MAX_FILE_BYTES = InputHistory.MAX_BYTES + 1024;
    private final File game;
    private final Path directory;

    CheckpointStore(File game) {
        this.game = game;
        this.directory = game.toPath().resolve("livemaker-saves");
    }

    static final class Checkpoint {
        final InputHistory inputs;
        final String sceneHash;
        final boolean legacy;

        Checkpoint(InputHistory inputs, String sceneHash, boolean legacy) {
            this.inputs = inputs;
            this.sceneHash = sceneHash;
            this.legacy = legacy;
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

    void save(int slot, InputHistory inputs, String sceneHash) throws IOException, JSONException {
        JSONObject json = new JSONObject();
        json.put("version", 2);
        json.put("archive", archiveHash());
        json.put("scene", sceneHash);
        json.put("inputs", inputs.toJson());
        byte[] data = json.toString().getBytes(StandardCharsets.UTF_8);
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
            byte[] block = new byte[1024];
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
        Object version = json.opt("version");
        boolean legacy = Integer.valueOf(1).equals(version);
        if (!legacy && !Integer.valueOf(2).equals(version)) throw new IOException("Unknown checkpoint format");
        Object archive = json.opt("archive");
        Object scene = json.opt("scene");
        JSONArray actions = json.optJSONArray("inputs");
        if (json.length() != 4 || !(archive instanceof String) || !(scene instanceof String)
                || !((String) scene).matches("[0-9a-f]{64}") || actions == null) {
            throw new IOException("Invalid checkpoint members");
        }
        InputHistory history = InputHistory.decode(actions, legacy);
        if (!archiveHash().equals(archive)) throw new IOException("Archive has changed");
        return new Checkpoint(history, (String) scene, legacy);
    }

    // Include semantically separate DAT and EXT files in an unambiguous order.
    private String archiveHash() throws IOException {
        File[] members = game.listFiles();
        if (members == null) throw new IOException("Game directory unreadable");
        MessageDigest sum = digest();
        for (String expected : new String[]{"game.dat", "game.ext"}) {
            File match = null;
            for (File file : members) {
                if (file.getName().equalsIgnoreCase(expected)) {
                    if (match != null) throw new IOException("Ambiguous game file");
                    match = file;
                }
            }
            if (match == null) {
                if (expected.equals("game.dat")) throw new IOException("Missing game.dat");
                sum.update((byte) 0);
                continue;
            }
            Path p = match.toPath();
            BasicFileAttributes info = Files.readAttributes(p, BasicFileAttributes.class, LinkOption.NOFOLLOW_LINKS);
            if (!info.isRegularFile()) throw new IOException("Invalid game file");
            sum.update((byte) 1);
            sum.update(ByteBuffer.allocate(8).putLong(info.size()).array());
            try (InputStream in = Files.newInputStream(p, LinkOption.NOFOLLOW_LINKS)) {
                byte[] block = new byte[65536];
                long length = 0;
                for (int n; (n = in.read(block)) != -1;) {
                    sum.update(block, 0, n);
                    length += n;
                }
                if (length != info.size()) throw new IOException("Game changed during read");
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
