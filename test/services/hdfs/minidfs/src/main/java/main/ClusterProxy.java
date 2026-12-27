package main;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.URI;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import com.fasterxml.jackson.databind.node.ObjectNode;
import com.sun.net.httpserver.Headers;
import com.sun.net.httpserver.HttpExchange;
import com.sun.net.httpserver.HttpServer;

import org.apache.hadoop.hdfs.protocol.proto.ClientNamenodeProtocolProtos.AddBlockRequestProto;
import org.apache.hadoop.hdfs.protocol.proto.ClientNamenodeProtocolProtos.AddBlockResponseProto;
import org.apache.hadoop.hdfs.protocol.proto.ClientNamenodeProtocolProtos.AppendResponseProto;
import org.apache.hadoop.hdfs.protocol.proto.ClientNamenodeProtocolProtos.GetAdditionalDatanodeRequestProto;
import org.apache.hadoop.hdfs.protocol.proto.ClientNamenodeProtocolProtos.GetAdditionalDatanodeResponseProto;
import org.apache.hadoop.hdfs.protocol.proto.ClientNamenodeProtocolProtos.GetBlockLocationsResponseProto;
import org.apache.hadoop.hdfs.protocol.proto.ClientNamenodeProtocolProtos.GetListingResponseProto;
import org.apache.hadoop.hdfs.protocol.proto.ClientNamenodeProtocolProtos.GetServerDefaultsResponseProto;
import org.apache.hadoop.hdfs.protocol.proto.ClientNamenodeProtocolProtos.UpdateBlockForPipelineResponseProto;
import org.apache.hadoop.hdfs.protocol.proto.ClientNamenodeProtocolProtos.UpdatePipelineRequestProto;
import org.apache.hadoop.hdfs.protocol.proto.DataTransferProtos.OpWriteBlockProto;
import org.apache.hadoop.hdfs.protocol.proto.HdfsProtos.DatanodeIDProto;
import org.apache.hadoop.hdfs.protocol.proto.HdfsProtos.DatanodeInfoProto;
import org.apache.hadoop.hdfs.protocol.proto.HdfsProtos.HdfsFileStatusProto;
import org.apache.hadoop.hdfs.protocol.proto.HdfsProtos.LocatedBlockProto;
import org.apache.hadoop.hdfs.protocol.proto.HdfsProtos.LocatedBlocksProto;
import org.apache.hadoop.ipc.protobuf.ProtobufRpcEngine2Protos.RequestHeaderProto;
import org.apache.hadoop.ipc.protobuf.RpcHeaderProtos.RpcRequestHeaderProto;
import org.apache.hadoop.ipc.protobuf.RpcHeaderProtos.RpcResponseHeaderProto;
import org.apache.hadoop.thirdparty.protobuf.MessageLite;

final class ClusterProxy implements AutoCloseable {

    private static final ObjectMapper JSON = new ObjectMapper();
    private static final int DATA_TRANSFER_VERSION = 28;
    private static final int OP_WRITE_BLOCK = 80;
    private static final Set<String> HOP_BY_HOP = Set.of(
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
        "host",
        "content-length",
        "expect"
    );

    static final class HostPort {
        final String host;
        final int port;

        HostPort(String host, int port) {
            this.host = host;
            this.port = port;
        }

        static HostPort parse(String raw) {
            if (raw.startsWith("[")) {
                int end = raw.indexOf(']');
                if (end < 0 || end + 2 > raw.length() || raw.charAt(end + 1) != ':') {
                    throw new IllegalArgumentException("invalid host:port: " + raw);
                }
                return new HostPort(raw.substring(1, end), Integer.parseInt(raw.substring(end + 2)));
            }
            int colon = raw.lastIndexOf(':');
            if (colon <= 0 || colon == raw.length() - 1) {
                throw new IllegalArgumentException("invalid host:port: " + raw);
            }
            return new HostPort(raw.substring(0, colon), Integer.parseInt(raw.substring(colon + 1)));
        }

        @Override
        public String toString() {
            return host + ":" + port;
        }
    }

    static final class DataNodeTarget {
        final int index;
        final int internalXferPort;
        final int internalHttpPort;
        final int proxyXferPort;

        DataNodeTarget(int index, int internalXferPort, int internalHttpPort, int proxyXferPort) {
            this.index = index;
            this.internalXferPort = internalXferPort;
            this.internalHttpPort = internalHttpPort;
            this.proxyXferPort = proxyXferPort;
        }
    }

    static final class AdvertiseConfig {
        final List<HostPort> datanodes;
        final HostPort kms;

        AdvertiseConfig(List<HostPort> datanodes, HostPort kms) {
            this.datanodes = Collections.unmodifiableList(new ArrayList<>(datanodes));
            this.kms = kms;
        }
    }

    private final int nnPort;
    private final int internalNnRpcPort;
    private final int httpPort;
    private final int internalNnHttpPort;
    private final int kmsPort;
    private final int internalKmsPort;
    private final List<DataNodeTarget> datanodes;
    private final Map<Integer, DataNodeTarget> byInternalXfer = new HashMap<>();
    private final Map<Integer, DataNodeTarget> byInternalHttp = new HashMap<>();
    private final List<ServerSocket> sockets = new ArrayList<>();
    private final ExecutorService pool = Executors.newCachedThreadPool(r -> {
        Thread t = new Thread(r, "minidfs-proxy");
        t.setDaemon(true);
        return t;
    });

    private volatile AdvertiseConfig advertise;
    private HttpServer httpServer;

    ClusterProxy(
        int nnPort,
        int internalNnRpcPort,
        int httpPort,
        int internalNnHttpPort,
        int kmsPort,
        int internalKmsPort,
        List<DataNodeTarget> datanodes,
        AdvertiseConfig initialAdvertise
    ) {
        this.nnPort = nnPort;
        this.internalNnRpcPort = internalNnRpcPort;
        this.httpPort = httpPort;
        this.internalNnHttpPort = internalNnHttpPort;
        this.kmsPort = kmsPort;
        this.internalKmsPort = internalKmsPort;
        this.datanodes = Collections.unmodifiableList(new ArrayList<>(datanodes));
        this.advertise = initialAdvertise;
        for (DataNodeTarget dn : datanodes) {
            byInternalXfer.put(dn.internalXferPort, dn);
            byInternalHttp.put(dn.internalHttpPort, dn);
        }
    }

    void start() throws IOException {
        startRpcProxy();
        for (DataNodeTarget dn : datanodes) {
            startDataNodeProxy(dn);
        }
        if (internalKmsPort > 0) {
            startRawTcpProxy(kmsPort, internalKmsPort);
        }
        startHttpProxy();
    }

    @Override
    public void close() {
        if (httpServer != null) {
            httpServer.stop(0);
        }
        for (ServerSocket server : sockets) {
            closeQuietly(server);
        }
        pool.shutdownNow();
    }

    private void startRpcProxy() throws IOException {
        ServerSocket server = new ServerSocket(nnPort, 64, InetAddress.getByName("0.0.0.0"));
        sockets.add(server);
        pool.submit(() -> {
            while (!server.isClosed()) {
                try {
                    Socket client = server.accept();
                    pool.submit(() -> handleRpcConnection(client));
                } catch (IOException e) {
                    if (!server.isClosed()) {
                        e.printStackTrace(System.err);
                    }
                    break;
                }
            }
        });
    }

    private void handleRpcConnection(Socket client) {
        Socket upstream = null;
        try {
            client.setTcpNoDelay(true);
            upstream = new Socket("127.0.0.1", internalNnRpcPort);
            upstream.setTcpNoDelay(true);

            DataInputStream clientIn = new DataInputStream(client.getInputStream());
            DataOutputStream clientOut = new DataOutputStream(client.getOutputStream());
            DataInputStream upstreamIn = new DataInputStream(upstream.getInputStream());
            DataOutputStream upstreamOut = new DataOutputStream(upstream.getOutputStream());

            byte[] handshake = new byte[7];
            clientIn.readFully(handshake);
            upstreamOut.write(handshake);
            upstreamOut.flush();

            // Rewrite only plaintext simple-auth frames; pass SASL traffic through untouched.
            if (handshake[6] != 0) {
                bridgeRaw(client, upstream, clientIn, clientOut, upstreamIn, upstreamOut);
                return;
            }

            String fallbackHost = client.getLocalAddress().getHostAddress();
            ConcurrentHashMap<Integer, String> pendingMethods = new ConcurrentHashMap<>();
            Socket upstreamSocket = upstream;

            pool.submit(() -> {
                try {
                    while (true) {
                        int length;
                        try {
                            length = clientIn.readInt();
                        } catch (EOFException eof) {
                            break;
                        }
                        byte[] frame = new byte[length];
                        clientIn.readFully(frame);
                        byte[] outFrame = rewriteRpcRequest(frame, pendingMethods);
                        upstreamOut.writeInt(outFrame.length);
                        upstreamOut.write(outFrame);
                        upstreamOut.flush();
                    }
                } catch (IOException ignored) {
                } finally {
                    closeQuietly(upstreamSocket);
                    closeQuietly(client);
                }
            });

            while (true) {
                int length;
                try {
                    length = upstreamIn.readInt();
                } catch (EOFException eof) {
                    break;
                }
                byte[] frame = new byte[length];
                upstreamIn.readFully(frame);
                byte[] outFrame = rewriteRpcResponse(frame, pendingMethods, fallbackHost);
                clientOut.writeInt(outFrame.length);
                clientOut.write(outFrame);
                clientOut.flush();
            }
        } catch (IOException ignored) {
        } finally {
            closeQuietly(upstream);
            closeQuietly(client);
        }
    }

    private byte[] rewriteRpcRequest(byte[] frame, ConcurrentHashMap<Integer, String> pendingMethods)
        throws IOException {
        ByteArrayInputStream in = new ByteArrayInputStream(frame);
        RpcRequestHeaderProto rpcHeader = RpcRequestHeaderProto.parseDelimitedFrom(in);
        if (rpcHeader == null || rpcHeader.getCallId() < 0 || in.available() == 0) {
            return frame;
        }
        RequestHeaderProto reqHeader = RequestHeaderProto.parseDelimitedFrom(in);
        if (reqHeader == null) {
            return frame;
        }
        String method = reqHeader.getMethodName();
        pendingMethods.put(rpcHeader.getCallId(), method);
        if (in.available() == 0) {
            return frame;
        }
        MessageLite rewritten;
        switch (method) {
            case "addBlock":
                AddBlockRequestProto.Builder addReq = AddBlockRequestProto.parseDelimitedFrom(in).toBuilder();
                boolean changed = false;
                for (DatanodeInfoProto.Builder dn : addReq.getExcludeNodesBuilderList()) {
                    changed |= reverseDatanodeInfo(dn);
                }
                rewritten = changed ? addReq.build() : null;
                break;
            case "updatePipeline":
                UpdatePipelineRequestProto.Builder updReq = UpdatePipelineRequestProto.parseDelimitedFrom(in).toBuilder();
                boolean updChanged = false;
                for (DatanodeIDProto.Builder dn : updReq.getNewNodesBuilderList()) {
                    updChanged |= reverseDatanodeId(dn);
                }
                rewritten = updChanged ? updReq.build() : null;
                break;
            case "getAdditionalDatanode":
                GetAdditionalDatanodeRequestProto.Builder moreReq =
                    GetAdditionalDatanodeRequestProto.parseDelimitedFrom(in).toBuilder();
                boolean moreChanged = false;
                for (DatanodeInfoProto.Builder dn : moreReq.getExistingsBuilderList()) {
                    moreChanged |= reverseDatanodeInfo(dn);
                }
                for (DatanodeInfoProto.Builder dn : moreReq.getExcludesBuilderList()) {
                    moreChanged |= reverseDatanodeInfo(dn);
                }
                rewritten = moreChanged ? moreReq.build() : null;
                break;
            default:
                rewritten = null;
                break;
        }
        if (rewritten == null) {
            return frame;
        }
        ByteArrayOutputStream out = new ByteArrayOutputStream(frame.length + 32);
        rpcHeader.writeDelimitedTo(out);
        reqHeader.writeDelimitedTo(out);
        rewritten.writeDelimitedTo(out);
        return out.toByteArray();
    }

    private byte[] rewriteRpcResponse(
        byte[] frame,
        ConcurrentHashMap<Integer, String> pendingMethods,
        String fallbackHost
    ) throws IOException {
        ByteArrayInputStream in = new ByteArrayInputStream(frame);
        RpcResponseHeaderProto respHeader = RpcResponseHeaderProto.parseDelimitedFrom(in);
        if (respHeader == null) {
            return frame;
        }
        String method = pendingMethods.remove(respHeader.getCallId());
        if (method == null
            || respHeader.getStatus() != RpcResponseHeaderProto.RpcStatusProto.SUCCESS
            || in.available() == 0) {
            return frame;
        }
        MessageLite rewritten;
        switch (method) {
            case "getBlockLocations": {
                GetBlockLocationsResponseProto.Builder b =
                    GetBlockLocationsResponseProto.parseDelimitedFrom(in).toBuilder();
                if (!b.hasLocations() || !rewriteLocatedBlocks(b.getLocationsBuilder(), fallbackHost)) {
                    return frame;
                }
                rewritten = b.build();
                break;
            }
            case "addBlock": {
                AddBlockResponseProto.Builder b = AddBlockResponseProto.parseDelimitedFrom(in).toBuilder();
                if (!b.hasBlock() || !rewriteLocatedBlock(b.getBlockBuilder(), fallbackHost)) {
                    return frame;
                }
                rewritten = b.build();
                break;
            }
            case "append": {
                AppendResponseProto.Builder b = AppendResponseProto.parseDelimitedFrom(in).toBuilder();
                boolean changed = false;
                if (b.hasBlock()) {
                    changed |= rewriteLocatedBlock(b.getBlockBuilder(), fallbackHost);
                }
                if (b.hasStat() && b.getStatBuilder().hasLocations()) {
                    changed |= rewriteLocatedBlocks(b.getStatBuilder().getLocationsBuilder(), fallbackHost);
                }
                if (!changed) {
                    return frame;
                }
                rewritten = b.build();
                break;
            }
            case "updateBlockForPipeline": {
                UpdateBlockForPipelineResponseProto.Builder b =
                    UpdateBlockForPipelineResponseProto.parseDelimitedFrom(in).toBuilder();
                if (!b.hasBlock() || !rewriteLocatedBlock(b.getBlockBuilder(), fallbackHost)) {
                    return frame;
                }
                rewritten = b.build();
                break;
            }
            case "getAdditionalDatanode": {
                GetAdditionalDatanodeResponseProto.Builder b =
                    GetAdditionalDatanodeResponseProto.parseDelimitedFrom(in).toBuilder();
                if (!b.hasBlock() || !rewriteLocatedBlock(b.getBlockBuilder(), fallbackHost)) {
                    return frame;
                }
                rewritten = b.build();
                break;
            }
            case "getListing": {
                GetListingResponseProto.Builder b = GetListingResponseProto.parseDelimitedFrom(in).toBuilder();
                boolean changed = false;
                if (b.hasDirList()) {
                    for (HdfsFileStatusProto.Builder entry : b.getDirListBuilder().getPartialListingBuilderList()) {
                        if (entry.hasLocations()) {
                            changed |= rewriteLocatedBlocks(entry.getLocationsBuilder(), fallbackHost);
                        }
                    }
                }
                if (!changed) {
                    return frame;
                }
                rewritten = b.build();
                break;
            }
            case "getServerDefaults": {
                GetServerDefaultsResponseProto.Builder b =
                    GetServerDefaultsResponseProto.parseDelimitedFrom(in).toBuilder();
                if (!b.hasServerDefaults() || !b.getServerDefaultsBuilder().hasKeyProviderUri()) {
                    return frame;
                }
                String orig = b.getServerDefaultsBuilder().getKeyProviderUri();
                String mapped = rewriteKmsUri(orig, fallbackHost);
                if (mapped.equals(orig)) {
                    return frame;
                }
                b.getServerDefaultsBuilder().setKeyProviderUri(mapped);
                rewritten = b.build();
                break;
            }
            default:
                return frame;
        }
        ByteArrayOutputStream out = new ByteArrayOutputStream(frame.length + 64);
        respHeader.writeDelimitedTo(out);
        rewritten.writeDelimitedTo(out);
        return out.toByteArray();
    }

    private boolean rewriteLocatedBlocks(LocatedBlocksProto.Builder blocks, String fallbackHost) {
        boolean changed = false;
        for (LocatedBlockProto.Builder block : blocks.getBlocksBuilderList()) {
            changed |= rewriteLocatedBlock(block, fallbackHost);
        }
        if (blocks.hasLastBlock()) {
            changed |= rewriteLocatedBlock(blocks.getLastBlockBuilder(), fallbackHost);
        }
        return changed;
    }

    private boolean rewriteLocatedBlock(LocatedBlockProto.Builder block, String fallbackHost) {
        boolean changed = false;
        for (DatanodeInfoProto.Builder loc : block.getLocsBuilderList()) {
            if (loc.hasId()) {
                changed |= rewriteDatanodeId(loc.getIdBuilder(), fallbackHost);
            }
        }
        return changed;
    }

    private boolean rewriteDatanodeId(DatanodeIDProto.Builder id, String fallbackHost) {
        DataNodeTarget target = byInternalXfer.get(id.getXferPort());
        if (target == null) {
            return false;
        }
        AdvertiseConfig adv = advertise;
        HostPort mapped = (target.index < adv.datanodes.size())
            ? adv.datanodes.get(target.index)
            : new HostPort(fallbackHost, target.proxyXferPort);
        id.setIpAddr(mapped.host);
        id.setHostName(mapped.host);
        id.setXferPort(mapped.port);
        return true;
    }

    private boolean reverseDatanodeInfo(DatanodeInfoProto.Builder info) {
        return info.hasId() && reverseDatanodeId(info.getIdBuilder());
    }

    private boolean reverseDatanodeId(DatanodeIDProto.Builder id) {
        int port = id.getXferPort();
        AdvertiseConfig adv = advertise;
        for (int i = 0; i < adv.datanodes.size() && i < datanodes.size(); i++) {
            HostPort mapped = adv.datanodes.get(i);
            if (mapped.port == port && (mapped.host.equals(id.getIpAddr()) || mapped.host.equals(id.getHostName()))) {
                DataNodeTarget target = datanodes.get(i);
                id.setIpAddr("127.0.0.1");
                id.setHostName("127.0.0.1");
                id.setXferPort(target.internalXferPort);
                return true;
            }
        }
        for (DataNodeTarget target : datanodes) {
            if (target.proxyXferPort == port) {
                id.setIpAddr("127.0.0.1");
                id.setHostName("127.0.0.1");
                id.setXferPort(target.internalXferPort);
                return true;
            }
        }
        return false;
    }

    private String rewriteKmsUri(String original, String fallbackHost) {
        if (internalKmsPort <= 0) {
            return original;
        }
        int at = original.indexOf('@');
        if (at < 0) {
            return original;
        }
        int pathStart = original.indexOf('/', at + 1);
        String authority = pathStart >= 0 ? original.substring(at + 1, pathStart) : original.substring(at + 1);
        String suffix = pathStart >= 0 ? original.substring(pathStart) : "";
        HostPort origAddr;
        try {
            origAddr = HostPort.parse(authority);
        } catch (IllegalArgumentException e) {
            return original;
        }
        if (origAddr.port != internalKmsPort) {
            return original;
        }
        AdvertiseConfig adv = advertise;
        HostPort mapped = adv.kms != null ? adv.kms : new HostPort(fallbackHost, kmsPort);
        return original.substring(0, at + 1) + mapped + suffix;
    }

    private void startDataNodeProxy(DataNodeTarget dn) throws IOException {
        ServerSocket server = new ServerSocket(dn.proxyXferPort, 64, InetAddress.getByName("0.0.0.0"));
        sockets.add(server);
        pool.submit(() -> {
            while (!server.isClosed()) {
                try {
                    Socket client = server.accept();
                    pool.submit(() -> handleDataNodeConnection(client, dn));
                } catch (IOException e) {
                    if (!server.isClosed()) {
                        e.printStackTrace(System.err);
                    }
                    break;
                }
            }
        });
    }

    private void handleDataNodeConnection(Socket client, DataNodeTarget dn) {
        Socket upstream = null;
        try {
            client.setTcpNoDelay(true);
            upstream = new Socket("127.0.0.1", dn.internalXferPort);
            upstream.setTcpNoDelay(true);

            InputStream clientIn = client.getInputStream();
            OutputStream clientOut = client.getOutputStream();
            InputStream upstreamIn = upstream.getInputStream();
            OutputStream upstreamOut = upstream.getOutputStream();

            // Multi-datanode write pipelines carry downstream targets that must resolve inside the container.
            if (datanodes.size() > 1) {
                DataInputStream din = new DataInputStream(clientIn);
                byte[] head = new byte[3];
                din.readFully(head);
                int version = ((head[0] & 0xFF) << 8) | (head[1] & 0xFF);
                int op = head[2] & 0xFF;
                upstreamOut.write(head);
                if (version == DATA_TRANSFER_VERSION && op == OP_WRITE_BLOCK) {
                    OpWriteBlockProto.Builder proto = OpWriteBlockProto.parseDelimitedFrom(din).toBuilder();
                    for (DatanodeInfoProto.Builder target : proto.getTargetsBuilderList()) {
                        reverseDatanodeInfo(target);
                    }
                    if (proto.hasSource()) {
                        reverseDatanodeInfo(proto.getSourceBuilder());
                    }
                    proto.build().writeDelimitedTo(upstreamOut);
                }
                upstreamOut.flush();
            }

            bridgeRaw(client, upstream, clientIn, clientOut, upstreamIn, upstreamOut);
        } catch (IOException ignored) {
        } finally {
            closeQuietly(upstream);
            closeQuietly(client);
        }
    }

    private void startRawTcpProxy(int listenPort, int targetPort) throws IOException {
        ServerSocket server = new ServerSocket(listenPort, 64, InetAddress.getByName("0.0.0.0"));
        sockets.add(server);
        pool.submit(() -> {
            while (!server.isClosed()) {
                try {
                    Socket client = server.accept();
                    pool.submit(() -> {
                        Socket upstream = null;
                        try {
                            client.setTcpNoDelay(true);
                            upstream = new Socket("127.0.0.1", targetPort);
                            upstream.setTcpNoDelay(true);
                            bridgeRaw(
                                client,
                                upstream,
                                client.getInputStream(),
                                client.getOutputStream(),
                                upstream.getInputStream(),
                                upstream.getOutputStream()
                            );
                        } catch (IOException ignored) {
                        } finally {
                            closeQuietly(upstream);
                            closeQuietly(client);
                        }
                    });
                } catch (IOException e) {
                    if (!server.isClosed()) {
                        e.printStackTrace(System.err);
                    }
                    break;
                }
            }
        });
    }

    private void bridgeRaw(
        Socket client,
        Socket upstream,
        InputStream clientIn,
        OutputStream clientOut,
        InputStream upstreamIn,
        OutputStream upstreamOut
    ) throws IOException {
        pool.submit(() -> {
            try {
                copyStream(clientIn, upstreamOut);
                if (!upstream.isOutputShutdown()) {
                    upstream.shutdownOutput();
                }
            } catch (IOException ignored) {
                closeQuietly(upstream);
                closeQuietly(client);
            }
        });
        copyStream(upstreamIn, clientOut);
        if (!client.isOutputShutdown()) {
            client.shutdownOutput();
        }
    }

    private void startHttpProxy() throws IOException {
        httpServer = HttpServer.create(new InetSocketAddress("0.0.0.0", httpPort), 64);
        httpServer.setExecutor(pool);
        httpServer.createContext("/_minidfs/status", this::handleStatus);
        httpServer.createContext("/_minidfs/advertise", this::handleAdvertise);
        httpServer.createContext("/", this::handleHttpProxy);
        httpServer.start();
    }

    private void handleStatus(HttpExchange exchange) throws IOException {
        ObjectNode node = JSON.createObjectNode();
        node.put("ready", true);
        node.put("datanodes", datanodes.size());
        node.put("kms", internalKmsPort > 0);
        sendJson(exchange, 200, node);
    }

    private void handleAdvertise(HttpExchange exchange) throws IOException {
        if (!"POST".equalsIgnoreCase(exchange.getRequestMethod())) {
            sendJson(exchange, 405, JSON.createObjectNode().put("error", "method not allowed"));
            return;
        }
        try {
            JsonNode body = JSON.readTree(exchange.getRequestBody());
            List<HostPort> dnList = new ArrayList<>();
            JsonNode dnNode = body.get("datanodes");
            if (dnNode != null && dnNode.isArray()) {
                for (JsonNode item : dnNode) {
                    dnList.add(HostPort.parse(item.asText()));
                }
            }
            HostPort kmsAddr = null;
            JsonNode kmsNode = body.get("kms");
            if (kmsNode != null && !kmsNode.isNull() && !kmsNode.asText().isEmpty()) {
                kmsAddr = HostPort.parse(kmsNode.asText());
            }
            this.advertise = new AdvertiseConfig(dnList, kmsAddr);
            sendJson(exchange, 200, JSON.createObjectNode().put("ok", true));
        } catch (Exception e) {
            sendJson(exchange, 400, JSON.createObjectNode().put("error", String.valueOf(e.getMessage())));
        }
    }

    private void handleHttpProxy(HttpExchange exchange) throws IOException {
        URI reqUri = exchange.getRequestURI();
        String rawPath = reqUri.getRawPath();
        String rawQuery = reqUri.getRawQuery();
        String method = exchange.getRequestMethod();
        String hostHeader = exchange.getRequestHeaders().getFirst("Host");
        if (hostHeader == null || hostHeader.isEmpty()) {
            hostHeader = "127.0.0.1:" + httpPort;
        }

        int targetPort = internalNnHttpPort;
        String targetRawPath = rawPath;
        boolean toDataNode = false;
        if (rawPath.startsWith("/_dn/")) {
            int nextSlash = rawPath.indexOf('/', 5);
            if (nextSlash < 0) {
                exchange.sendResponseHeaders(400, -1);
                exchange.close();
                return;
            }
            int index = Integer.parseInt(rawPath.substring(5, nextSlash));
            if (index < 0 || index >= datanodes.size()) {
                exchange.sendResponseHeaders(404, -1);
                exchange.close();
                return;
            }
            targetPort = datanodes.get(index).internalHttpPort;
            targetRawPath = rawPath.substring(nextSlash);
            toDataNode = true;
        }

        String targetUrl = "http://127.0.0.1:" + targetPort + targetRawPath
            + (rawQuery != null ? "?" + rawQuery : "");
        HttpURLConnection conn = (HttpURLConnection) new URL(targetUrl).openConnection();
        conn.setInstanceFollowRedirects(false);
        conn.setRequestMethod(method);

        long contentLength = -1;
        boolean chunked = false;
        for (Map.Entry<String, List<String>> entry : exchange.getRequestHeaders().entrySet()) {
            String key = entry.getKey();
            if (key == null) {
                continue;
            }
            String lower = key.toLowerCase(Locale.ROOT);
            if ("content-length".equals(lower) && !entry.getValue().isEmpty()) {
                contentLength = Long.parseLong(entry.getValue().get(0).trim());
                continue;
            }
            if ("transfer-encoding".equals(lower)) {
                chunked = entry.getValue().stream().anyMatch(v -> v.toLowerCase(Locale.ROOT).contains("chunked"));
                continue;
            }
            if (HOP_BY_HOP.contains(lower) || "expect".equals(lower) || "accept-encoding".equals(lower)) {
                continue;
            }
            for (String value : entry.getValue()) {
                conn.addRequestProperty(key, value);
            }
        }

        if ("PUT".equalsIgnoreCase(method) || "POST".equalsIgnoreCase(method)) {
            conn.setDoOutput(true);
            if (contentLength >= 0) {
                conn.setFixedLengthStreamingMode(contentLength);
                if (contentLength > 0) {
                    try (OutputStream out = conn.getOutputStream()) {
                        copyStream(exchange.getRequestBody(), out);
                    }
                } else {
                    conn.getOutputStream().close();
                }
            } else if (chunked) {
                conn.setChunkedStreamingMode(65536);
                try (OutputStream out = conn.getOutputStream()) {
                    copyStream(exchange.getRequestBody(), out);
                }
            } else {
                conn.setFixedLengthStreamingMode(0L);
                conn.getOutputStream().close();
            }
        }

        int status = conn.getResponseCode();
        InputStream respStream = status >= 400 ? conn.getErrorStream() : conn.getInputStream();

        Headers outHeaders = exchange.getResponseHeaders();
        String contentType = null;
        for (Map.Entry<String, List<String>> entry : conn.getHeaderFields().entrySet()) {
            String key = entry.getKey();
            if (key == null) {
                continue;
            }
            String lower = key.toLowerCase(Locale.ROOT);
            if (HOP_BY_HOP.contains(lower) || "content-length".equals(lower)) {
                continue;
            }
            if ("content-type".equals(lower) && !entry.getValue().isEmpty()) {
                contentType = entry.getValue().get(0);
            }
            if ("location".equals(lower)) {
                for (String value : entry.getValue()) {
                    outHeaders.add(key, rewriteWebHdfsLocation(value, hostHeader));
                }
                continue;
            }
            for (String value : entry.getValue()) {
                outHeaders.add(key, value);
            }
        }

        boolean maybeLocationJson = !toDataNode
            && (status == 200 || status == 201)
            && contentType != null
            && contentType.toLowerCase(Locale.ROOT).contains("json")
            && respStream != null;

        try {
            if (maybeLocationJson) {
                byte[] body = readAll(respStream);
                byte[] rewritten = rewriteLocationJson(body, hostHeader);
                exchange.sendResponseHeaders(status, rewritten.length == 0 ? -1 : rewritten.length);
                if (rewritten.length > 0) {
                    try (OutputStream out = exchange.getResponseBody()) {
                        out.write(rewritten);
                    }
                }
            } else if ("HEAD".equalsIgnoreCase(method) || status == 204 || status == 304 || respStream == null) {
                exchange.sendResponseHeaders(status, -1);
            } else {
                long respLen = conn.getContentLengthLong();
                if (respLen == 0) {
                    exchange.sendResponseHeaders(status, -1);
                } else {
                    exchange.sendResponseHeaders(status, respLen > 0 ? respLen : 0);
                    try (OutputStream out = exchange.getResponseBody()) {
                        copyStream(respStream, out);
                    }
                }
            }
        } finally {
            closeQuietly(respStream);
            exchange.close();
        }
    }

    private String rewriteWebHdfsLocation(String location, String hostHeader) {
        try {
            URI uri = URI.create(location);
            DataNodeTarget target = byInternalHttp.get(uri.getPort());
            if (target == null) {
                return location;
            }
            String rawPath = uri.getRawPath();
            String rawQuery = uri.getRawQuery();
            return "http://" + hostHeader + "/_dn/" + target.index
                + (rawPath != null ? rawPath : "")
                + (rawQuery != null ? "?" + rawQuery : "");
        } catch (IllegalArgumentException e) {
            return location;
        }
    }

    private byte[] rewriteLocationJson(byte[] body, String hostHeader) {
        try {
            JsonNode tree = JSON.readTree(body);
            if (!tree.isObject() || !tree.has("Location") || !tree.get("Location").isTextual()) {
                return body;
            }
            String orig = tree.get("Location").asText();
            String mapped = rewriteWebHdfsLocation(orig, hostHeader);
            if (mapped.equals(orig)) {
                return body;
            }
            ((ObjectNode) tree).put("Location", mapped);
            return JSON.writeValueAsBytes(tree);
        } catch (IOException e) {
            return body;
        }
    }

    private static void sendJson(HttpExchange exchange, int status, JsonNode node) throws IOException {
        byte[] bytes = JSON.writeValueAsBytes(node);
        exchange.getResponseHeaders().set("Content-Type", "application/json");
        exchange.sendResponseHeaders(status, bytes.length);
        try (OutputStream out = exchange.getResponseBody()) {
            out.write(bytes);
        }
        exchange.close();
    }

    private static byte[] readAll(InputStream in) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        copyStream(in, out);
        return out.toByteArray();
    }

    private static void copyStream(InputStream in, OutputStream out) throws IOException {
        byte[] buf = new byte[65536];
        int n;
        while ((n = in.read(buf)) >= 0) {
            out.write(buf, 0, n);
            out.flush();
        }
    }

    private static void closeQuietly(AutoCloseable resource) {
        if (resource != null) {
            try {
                resource.close();
            } catch (Exception ignored) {
            }
        }
    }
}
