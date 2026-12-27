import java.io.*;
import java.util.zip.GZIPInputStream;

public class UntarTest {
    static int entries = 0, files = 0, symlinks = 0, symfail = 0;
    public static void main(String[] a) throws Exception {
        InputStream in = new GZIPInputStream(new FileInputStream(a[0]), 65536);
        untar(in, new File(a[1]));
        System.out.println("entries=" + entries + " files=" + files + " sym=" + symlinks + " symfail=" + symfail);
        File py = new File(a[1], "usr/bin/python3.12");
        System.out.println("python3.12 exists=" + py.exists() + " size=" + (py.exists() ? py.length() : -1));
    }
    static void untar(InputStream in, File dest) throws Exception {
        byte[] h = new byte[512];
        int zeroBlocks = 0;
        while (true) {
            int off = 0;
            while (off < 512) {
                int n = in.read(h, off, 512 - off);
                if (n < 0) return;
                off += n;
            }
            boolean allZero = true;
            for (byte x : h) if (x != 0) { allZero = false; break; }
            if (allZero) { if (++zeroBlocks >= 2) return; continue; }
            zeroBlocks = 0;
            String name = new String(h, 0, 100).trim();
            if (name.isEmpty()) continue;
            entries++;
            if (h[257] == 'u' && h[258] == 's') {
                String prefix = new String(h, 345, 155).trim();
                if (!prefix.isEmpty()) name = prefix + "/" + name;
            }
            long size = 0;
            for (int i = 0; i < 12; i++) {
                byte c = h[124 + i];
                if (c >= '0' && c <= '7') size = size * 8 + (c - '0');
            }
            char type = (h[156] == 0) ? '0' : (char) h[156];
            if (type == '5' || name.endsWith("/")) { new File(dest, name).mkdirs(); continue; }
            if (type == '2') {
                String link = new String(h, 157, 100).trim();
                File out = new File(dest, name);
                File p = out.getParentFile();
                if (p != null) p.mkdirs();
                out.delete();
                symlinks++;
                skipPad(in, size);
                skipPad(in, ((size + 511) / 512) * 512 - size);
                continue;
            }
            if (type != '0' && type != '7') {
                File p = new File(dest, name).getParentFile();
                if (p != null) p.mkdirs();
                skipPad(in, size);
                skipPad(in, ((size + 511) / 512) * 512 - size);
                continue;
            }
            File out = new File(dest, name);
            File parent = out.getParentFile();
            if (parent != null) parent.mkdirs();
            files++;
            FileOutputStream fo = new FileOutputStream(out);
            byte[] buf = new byte[65536];
            long left = size;
            while (left > 0) {
                int want = (int) Math.min(buf.length, left);
                int n = in.read(buf, 0, want);
                if (n < 0) break;
                fo.write(buf, 0, n);
                left -= n;
            }
            fo.close();
            skipPad(in, ((size + 511) / 512) * 512 - size);
        }
    }
    static void skipPad(InputStream in, long n) throws Exception {
        byte[] d = new byte[4096];
        while (n > 0) {
            int want = (int) Math.min(d.length, n);
            int r = in.read(d, 0, want);
            if (r < 0) break;
            n -= r;
        }
    }
}
