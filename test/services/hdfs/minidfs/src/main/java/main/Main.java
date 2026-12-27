/*
 * Licensed under the Apache License, Version 2.0 (the "License").
 * Copied from Kimahriman/hdfs-native (rust/hdfs-native/minidfs) and modified
 * to add --proxy mode, runtime port advertisement, fixture seeding, and
 * extra Hadoop configuration overrides.
 */
package main;

import java.io.DataOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.net.URL;
import java.nio.file.Files;
import java.nio.file.StandardCopyOption;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.CountDownLatch;

import org.apache.hadoop.conf.Configuration;
import org.apache.hadoop.crypto.key.KeyProvider;
import org.apache.hadoop.crypto.key.kms.server.MiniKMS;
import org.apache.hadoop.fs.FSDataOutputStream;
import org.apache.hadoop.fs.Path;
import org.apache.hadoop.fs.permission.FsPermission;
import org.apache.hadoop.hdfs.DFSConfigKeys;
import org.apache.hadoop.hdfs.DistributedFileSystem;
import org.apache.hadoop.hdfs.HdfsConfiguration;
import org.apache.hadoop.hdfs.MiniDFSCluster;
import org.apache.hadoop.hdfs.MiniDFSNNTopology;
import org.apache.hadoop.hdfs.client.HdfsAdmin;
import org.apache.hadoop.hdfs.client.HdfsClientConfigKeys;
import org.apache.hadoop.hdfs.security.token.delegation.DelegationTokenIdentifier;
import org.apache.hadoop.hdfs.server.datanode.DataNode;
import org.apache.hadoop.hdfs.server.federation.MiniRouterDFSCluster.RouterContext;
import org.apache.hadoop.hdfs.server.federation.RouterConfigBuilder;
import org.apache.hadoop.hdfs.server.federation.StateStoreDFSCluster;
import org.apache.hadoop.hdfs.server.federation.store.StateStoreService;
import org.apache.hadoop.io.Text;
import org.apache.hadoop.minikdc.MiniKdc;
import org.apache.hadoop.security.Credentials;
import org.apache.hadoop.security.Credentials.SerializedFormat;
import org.apache.hadoop.security.token.Token;

import static org.apache.hadoop.fs.CommonConfigurationKeysPublic.*;
import static org.apache.hadoop.fs.viewfs.Constants.*;
import static org.apache.hadoop.hdfs.client.HdfsClientConfigKeys.*;

public class Main {

    public static void main(String args[]) throws Exception {
        Set<String> flags = new HashSet<>();
        Map<String, String> opts = new HashMap<>();
        for (String arg : args) {
            if (arg.startsWith("--")) {
                int eq = arg.indexOf('=');
                if (eq > 0) {
                    opts.put(arg.substring(2, eq), arg.substring(eq + 1));
                } else {
                    opts.put(arg.substring(2), "true");
                }
            } else {
                flags.add(arg);
            }
        }

        boolean proxyMode = boolOpt(opts, "proxy", "MINIDFS_PROXY", false);
        int nnPort = intOpt(opts, "nn-port", "MINIDFS_NN_PORT", 9000);
        int httpPort = intOpt(opts, "http-port", "MINIDFS_HTTP_PORT", 9870);
        int dnPortBase = intOpt(opts, "dn-port", "MINIDFS_DN_PORT", 9866);
        int kmsPort = intOpt(opts, "kms-port", "MINIDFS_KMS_PORT", 9600);
        int configuredDataNodes = intOpt(opts, "datanodes", "MINIDFS_DATANODES", -1);
        String advertiseDatanodes = strOpt(opts, "advertise-datanodes", "MINIDFS_ADVERTISE_DATANODES");
        String advertiseKms = strOpt(opts, "advertise-kms", "MINIDFS_ADVERTISE_KMS");
        String seedDir = strOpt(opts, "seed-dir", "MINIDFS_SEED_DIR");
        String seedTarget = strOpt(opts, "seed-target", "MINIDFS_SEED_TARGET");
        String mkdirList = strOpt(opts, "mkdir", "MINIDFS_MKDIR");
        String extraConf = strOpt(opts, "conf", "MINIDFS_CONF");

        MiniKdc kdc = null;

        new File("target/test/delegation_token").delete();
        new File("target/test/core-site.xml").delete();

        Configuration conf = new Configuration();
        conf.set("dfs.blocksize", "16777216"); // 16 MiB instead of 128 MiB
        conf.setBoolean(DFSConfigKeys.DFS_NAMENODE_DELEGATION_TOKEN_ALWAYS_USE_KEY, true);
        if (extraConf != null && !extraConf.isEmpty()) {
            for (String entry : extraConf.split(",")) {
                int eq = entry.indexOf('=');
                if (eq > 0) {
                    conf.set(entry.substring(0, eq).trim(), entry.substring(eq + 1).trim());
                }
            }
        }
        if (flags.contains("trash")) {
            conf.set(FS_TRASH_INTERVAL_KEY, "60");
        }
        if (flags.contains("crc32")) {
            conf.set(DFS_CHECKSUM_TYPE_KEY, "CRC32");
        }

        if (flags.contains("security")) {
            kdc = new MiniKdc(MiniKdc.createConf(), new File("target/test/kdc"));
            kdc.setTransport("UDP");
            kdc.start();
            kdc.createPrincipal(new File("target/test/hdfs.keytab"), "hdfs/localhost", "HTTP/localhost");

            conf.set(HADOOP_SECURITY_AUTHENTICATION, "kerberos");
            conf.set(HADOOP_SECURITY_AUTHORIZATION, "true");
            conf.set("hadoop.proxyuser.hdfs.users", "*");
            conf.set("hadoop.proxyuser.hdfs.hosts", "*");
            if (flags.contains("privacy")) {
                conf.set(HADOOP_RPC_PROTECTION, "privacy");
                conf.set(DFS_DATA_TRANSFER_PROTECTION_KEY, "privacy");
                if (flags.contains("aes")) {
                    conf.set(DFS_ENCRYPT_DATA_TRANSFER_CIPHER_SUITES_KEY, "AES/CTR/NoPadding");
                }
            } else if (flags.contains("integrity")) {
                conf.set(HADOOP_RPC_PROTECTION, "integrity");
                conf.set(DFS_DATA_TRANSFER_PROTECTION_KEY, "integrity");
            } else {
                conf.set(HADOOP_RPC_PROTECTION, "authentication");
                conf.set(DFS_DATA_TRANSFER_PROTECTION_KEY, "authentication");
            }
            if (flags.contains("data_transfer_encryption")) {
                conf.set(DFSConfigKeys.DFS_ENCRYPT_DATA_TRANSFER_KEY, "true");
            }
            conf.set(DFSConfigKeys.DFS_NAMENODE_KEYTAB_FILE_KEY, "target/test/hdfs.keytab");
            conf.set(DFSConfigKeys.DFS_NAMENODE_KERBEROS_PRINCIPAL_KEY, "hdfs/localhost@" + kdc.getRealm());
            conf.set(DFSConfigKeys.DFS_DATANODE_KEYTAB_FILE_KEY, "target/test/hdfs.keytab");
            conf.set(DFSConfigKeys.DFS_DATANODE_KERBEROS_PRINCIPAL_KEY, "hdfs/localhost@" + kdc.getRealm());
            conf.set(DFSConfigKeys.DFS_BLOCK_ACCESS_TOKEN_ENABLE_KEY, "true");
            conf.set(DFSConfigKeys.IGNORE_SECURE_PORTS_FOR_TESTING_KEY, "true");
        }

        MiniKMS kms = null;
        int internalKmsPort = -1;
        if (flags.contains("kms")) {
            kms = startMiniKMS(kdc);
            URL kmsUrl = kms.getKMSUrl();
            internalKmsPort = kmsUrl.getPort();
            String kmsProviderUri = "kms://" + kmsUrl.getProtocol() + "@" + kmsUrl.getAuthority() + kmsUrl.getPath();
            conf.set("hadoop.security.key.provider.path", kmsProviderUri);
        }

        int numDataNodes = configuredDataNodes > 0 ? configuredDataNodes : (flags.contains("ec") ? 14 : 4);
        if (numDataNodes < 3) {
            conf.setInt(DFSConfigKeys.DFS_REPLICATION_KEY, numDataNodes);
        }

        HdfsConfiguration hdfsConf = new HdfsConfiguration(conf);

        MiniDFSCluster dfs = null;
        StateStoreDFSCluster routerDfs = null;
        ClusterProxy proxy = null;
        if (flags.contains("rbf")) {
            routerDfs = new StateStoreDFSCluster(false, 2);

            Configuration routerOverrides = new RouterConfigBuilder()
                .stateStore()
                .rpc()
                .build();

            routerDfs.addRouterOverrides(routerOverrides);
            routerDfs.startCluster(hdfsConf);
            routerDfs.startRouters();

            RouterContext routerContext = routerDfs.getRandomRouter();
            StateStoreService stateStore = routerContext.getRouter().getStateStore();
            routerDfs.createTestMountTable(stateStore);

            routerDfs.waitClusterUp();

            hdfsConf.addResource(routerDfs.generateClientConfiguration());
            hdfsConf.addResource(routerDfs.getRouterClientConf());
            hdfsConf.set(FS_DEFAULT_NAME_KEY, "hdfs://fed");
        } else {
            MiniDFSNNTopology nnTopology = generateTopology(flags, hdfsConf);

            dfs = new MiniDFSCluster.Builder(hdfsConf)
                .nameNodePort(proxyMode ? 0 : nnPort)
                .nameNodeHttpPort(proxyMode ? 0 : httpPort)
                .nnTopology(nnTopology)
                .numDataNodes(numDataNodes)
                .build();

            if (flags.contains("viewfs")) {
                hdfsConf.set(FS_DEFAULT_NAME_KEY, "viewfs://minidfs-viewfs");
            } else if (flags.contains("ha")) {
                hdfsConf.set(FS_DEFAULT_NAME_KEY, "hdfs://minidfs-ns");
            } else {
                hdfsConf.set(FS_DEFAULT_NAME_KEY, "hdfs://127.0.0.1:" + nnPort);
            }

            dfs.waitActive();

            int activeNamenode = 0;
            if (flags.contains("viewfs")) {
                dfs.transitionToActive(0);
                dfs.transitionToActive(2);
            } else if (flags.contains("ha")) {
                activeNamenode = 2;
                dfs.transitionToObserver(1);
                dfs.transitionToActive(activeNamenode);
            }

            DistributedFileSystem fs = dfs.getFileSystem(activeNamenode);

            if (flags.contains("ec")) {
                fs.enableErasureCodingPolicy("RS-3-2-1024k");
                fs.enableErasureCodingPolicy("RS-10-4-1024k");
                fs.mkdirs(new Path("/ec-3-2"), new FsPermission("755"));
                fs.mkdirs(new Path("/ec-6-3"), new FsPermission("755"));
                fs.mkdirs(new Path("/ec-10-4"), new FsPermission("755"));
                fs.setErasureCodingPolicy(new Path("/ec-3-2"), "RS-3-2-1024k");
                fs.setErasureCodingPolicy(new Path("/ec-6-3"), "RS-6-3-1024k");
                fs.setErasureCodingPolicy(new Path("/ec-10-4"), "RS-10-4-1024k");
            }

            if (flags.contains("crc32")) {
                try (FSDataOutputStream out = fs.create(new Path("/testfile-crc32"))) {
                    for (int i = 0; i < 1024; i++) {
                        out.writeInt(i);
                    }
                }
            }

            if (flags.contains("kms")) {
                KeyProvider keyProvider = fs.getClient().getKeyProvider();
                KeyProvider.Options keyOpts = new KeyProvider.Options(hdfsConf)
                    .setBitLength(128)
                    .setCipher("AES/CTR/NoPadding")
                    .setDescription("hdfs-native test key");
                keyProvider.createKey("test-key", keyOpts);
                keyProvider.flush();

                fs.mkdirs(new Path("/ezone"), new FsPermission("755"));
                HdfsAdmin admin = new HdfsAdmin(fs.getUri(), hdfsConf);
                admin.createEncryptionZone(new Path("/ezone"), "test-key");

                byte[] payload = "hdfs-native TDE round-trip test payload".getBytes();
                try (FSDataOutputStream out = fs.create(new Path("/ezone/file"))) {
                    out.write(payload);
                }
            }

            if (flags.contains("token")) {
                Credentials creds = new Credentials();
                if (flags.contains("ha")) {
                    Token<DelegationTokenIdentifier> token = dfs.getNameNodeRpc(2).getDelegationToken(null);
                    token.setService(new Text("ha-hdfs:minidfs-ns"));
                    creds.addToken(new Text("ha-hdfs:minidfs-ns"), token);
                } else {
                    Token<DelegationTokenIdentifier> token = dfs.getNameNodeRpc().getDelegationToken(null);
                    token.setService(new Text(dfs.getNameNode().getTokenServiceName()));
                    creds.addToken(new Text(dfs.getNameNode().getTokenServiceName()), token);
                }

                try (DataOutputStream os = new DataOutputStream(new FileOutputStream("target/test/delegation_token"))) {
                    creds.writeTokenStorageToStream(os, SerializedFormat.WRITABLE);
                }
            }

            if (mkdirList != null && !mkdirList.isEmpty()) {
                for (String dir : mkdirList.split(",")) {
                    String trimmed = dir.trim();
                    if (!trimmed.isEmpty()) {
                        fs.mkdirs(new Path(trimmed), new FsPermission("755"));
                    }
                }
            }

            if (seedDir != null && !seedDir.isEmpty()) {
                String target = (seedTarget != null && !seedTarget.isEmpty()) ? seedTarget : "/external";
                seedDirectory(fs, new File(seedDir), target);
            }

            if (proxyMode) {
                int internalNnRpcPort = dfs.getNameNodePort(activeNamenode);
                int internalNnHttpPort = dfs.getNameNode(activeNamenode).getHttpAddress().getPort();
                List<ClusterProxy.DataNodeTarget> dnTargets = new ArrayList<>();
                List<DataNode> nodes = dfs.getDataNodes();
                for (int i = 0; i < nodes.size(); i++) {
                    DataNode dn = nodes.get(i);
                    dnTargets.add(new ClusterProxy.DataNodeTarget(
                        i,
                        dn.getXferPort(),
                        dn.getInfoPort(),
                        dnPortBase + i
                    ));
                }
                proxy = new ClusterProxy(
                    nnPort,
                    internalNnRpcPort,
                    httpPort,
                    internalNnHttpPort,
                    kmsPort,
                    internalKmsPort,
                    dnTargets,
                    parseInitialAdvertise(advertiseDatanodes, advertiseKms)
                );
                proxy.start();
            }
        }

        File targetDir = new File("target/test");
        targetDir.mkdirs();
        File tmpConf = new File(targetDir, "core-site.xml.tmp");
        try (FileOutputStream fos = new FileOutputStream(tmpConf)) {
            hdfsConf.writeXml(fos);
        }
        Files.move(
            tmpConf.toPath(),
            new File(targetDir, "core-site.xml").toPath(),
            StandardCopyOption.REPLACE_EXISTING,
            StandardCopyOption.ATOMIC_MOVE
        );

        final ClusterProxy shutdownProxy = proxy;
        final MiniDFSCluster shutdownDfs = dfs;
        final StateStoreDFSCluster shutdownRouterDfs = routerDfs;
        final MiniKMS shutdownKms = kms;
        final MiniKdc shutdownKdc = kdc;
        Runtime.getRuntime().addShutdownHook(new Thread(() -> {
            if (shutdownProxy != null) {
                shutdownProxy.close();
            }
            if (shutdownDfs != null) {
                try {
                    shutdownDfs.close();
                } catch (Exception e) {
                    e.printStackTrace(System.err);
                }
            }
            if (shutdownRouterDfs != null) {
                try {
                    shutdownRouterDfs.shutdown();
                } catch (Exception e) {
                    e.printStackTrace(System.err);
                }
            }
            if (shutdownKms != null) {
                try {
                    shutdownKms.stop();
                } catch (Exception e) {
                    e.printStackTrace(System.err);
                }
            }
            if (shutdownKdc != null) {
                try {
                    shutdownKdc.stop();
                } catch (Exception e) {
                    e.printStackTrace(System.err);
                }
            }
        }, "minidfs-shutdown"));

        System.out.println("Ready!");
        if (flags.contains("security")) {
            System.out.println(kdc.getKrb5conf().toPath().toString());
        }

        new CountDownLatch(1).await();
    }

    private static boolean boolOpt(Map<String, String> opts, String key, String env, boolean fallback) {
        String raw = strOpt(opts, key, env);
        if (raw == null || raw.isEmpty()) {
            return fallback;
        }
        return "1".equals(raw) || "true".equalsIgnoreCase(raw);
    }

    private static int intOpt(Map<String, String> opts, String key, String env, int fallback) {
        String raw = strOpt(opts, key, env);
        if (raw == null || raw.isEmpty()) {
            return fallback;
        }
        return Integer.parseInt(raw);
    }

    private static String strOpt(Map<String, String> opts, String key, String env) {
        String val = opts.get(key);
        return val != null ? val : System.getenv(env);
    }

    private static ClusterProxy.AdvertiseConfig parseInitialAdvertise(String datanodes, String kms) {
        List<ClusterProxy.HostPort> dnList = new ArrayList<>();
        if (datanodes != null && !datanodes.isEmpty()) {
            for (String item : datanodes.split(",")) {
                String trimmed = item.trim();
                if (!trimmed.isEmpty()) {
                    dnList.add(ClusterProxy.HostPort.parse(trimmed));
                }
            }
        }
        ClusterProxy.HostPort kmsAddr = (kms != null && !kms.isEmpty())
            ? ClusterProxy.HostPort.parse(kms.trim())
            : null;
        return new ClusterProxy.AdvertiseConfig(dnList, kmsAddr);
    }

    private static void seedDirectory(DistributedFileSystem fs, File sourceDir, String targetDir) throws Exception {
        if (!sourceDir.isDirectory()) {
            return;
        }
        fs.mkdirs(new Path(targetDir), new FsPermission("755"));
        File[] files = sourceDir.listFiles();
        if (files == null) {
            return;
        }
        byte[] buf = new byte[65536];
        for (File file : files) {
            if (!file.isFile()) {
                continue;
            }
            Path dest = new Path(targetDir, file.getName());
            try (InputStream in = new FileInputStream(file);
                 FSDataOutputStream out = fs.create(dest, true)) {
                int n;
                while ((n = in.read(buf)) >= 0) {
                    out.write(buf, 0, n);
                }
            }
        }
    }

    private static MiniKMS startMiniKMS(MiniKdc kdc) throws Exception {
        File kmsDir = new File("target/test/kms").getAbsoluteFile();
        kmsDir.mkdirs();

        File keystoreFile = new File(kmsDir, "kms.keystore");
        if (keystoreFile.exists()) {
            keystoreFile.delete();
        }

        Configuration kmsConf = new Configuration(false);
        kmsConf.set(
            "hadoop.kms.key.provider.uri",
            "jceks://file@" + keystoreFile.toURI().getPath()
        );
        if (kdc != null) {
            kmsConf.set("hadoop.kms.authentication.type", "kerberos");
            kmsConf.set("hadoop.kms.authentication.kerberos.keytab",
                new File("target/test/hdfs.keytab").getAbsolutePath());
            kmsConf.set("hadoop.kms.authentication.kerberos.principal",
                "HTTP/localhost@" + kdc.getRealm());
            kmsConf.set("hadoop.kms.authentication.kerberos.name.rules",
                "RULE:[2:$1]\nDEFAULT");
        } else {
            kmsConf.set("hadoop.kms.authentication.type", "simple");
        }
        kmsConf.set("hadoop.kms.proxyuser.HTTP.users", "*");
        kmsConf.set("hadoop.kms.proxyuser.HTTP.hosts", "*");

        try (FileOutputStream fos = new FileOutputStream(new File(kmsDir, "kms-site.xml"))) {
            kmsConf.writeXml(fos);
        }
        try (FileOutputStream fos = new FileOutputStream(new File(kmsDir, "core-site.xml"))) {
            new Configuration(false).writeXml(fos);
        }
        Configuration aclsConf = new Configuration(false);
        for (String op : new String[] {
                "MANAGEMENT", "GENERATE_EEK", "DECRYPT_EEK", "READ", "ALL"}) {
            aclsConf.set("default.key.acl." + op, "*");
            aclsConf.set("whitelist.key.acl." + op, "*");
        }
        try (FileOutputStream fos = new FileOutputStream(new File(kmsDir, "kms-acls.xml"))) {
            aclsConf.writeXml(fos);
        }

        MiniKMS kms = new MiniKMS.Builder()
            .setKmsConfDir(kmsDir)
            .build();
        kms.start();
        return kms;
    }

    public static MiniDFSNNTopology generateTopology(Set<String> flags, Configuration conf) {
        MiniDFSNNTopology nnTopology = null;
        if (flags.contains("viewfs")) {
            nnTopology = MiniDFSNNTopology.simpleHAFederatedTopology(2);
            conf.set(HdfsClientConfigKeys.Failover.PROXY_PROVIDER_KEY_PREFIX + ".ns0", "org.apache.hadoop.hdfs.server.namenode.ha.ConfiguredFailoverProxyProvider");
            conf.set(HdfsClientConfigKeys.Failover.PROXY_PROVIDER_KEY_PREFIX + ".ns1", "org.apache.hadoop.hdfs.server.namenode.ha.ConfiguredFailoverProxyProvider");
            conf.set(DFSConfigKeys.DFS_NAMENODE_STATE_CONTEXT_ENABLED_KEY, "true");
            conf.set(DFSConfigKeys.DFS_HA_TAILEDITS_INPROGRESS_KEY, "true");
            conf.set(DFSConfigKeys.DFS_HA_TAILEDITS_PERIOD_KEY, "0ms");
            conf.set(CONFIG_VIEWFS_PREFIX + ".minidfs-viewfs.link./mount1", "hdfs://ns0/nested");
            conf.set(CONFIG_VIEWFS_PREFIX + ".minidfs-viewfs.linkFallback", "hdfs://ns1/nested");
        } else if (flags.contains("ha")) {
            nnTopology = MiniDFSNNTopology.simpleHATopology(3);
            conf.set(HdfsClientConfigKeys.Failover.PROXY_PROVIDER_KEY_PREFIX + ".minidfs-ns", "org.apache.hadoop.hdfs.server.namenode.ha.ObserverReadProxyProvider");
            conf.set(DFSConfigKeys.DFS_NAMENODE_STATE_CONTEXT_ENABLED_KEY, "true");
            conf.set(DFSConfigKeys.DFS_HA_TAILEDITS_INPROGRESS_KEY, "true");
            conf.set(DFSConfigKeys.DFS_HA_TAILEDITS_PERIOD_KEY, "0ms");
            conf.set(DFSConfigKeys.DFS_NAMENODE_ACCESSTIME_PRECISION_KEY, "0");
        }
        return nnTopology;
    }
}
