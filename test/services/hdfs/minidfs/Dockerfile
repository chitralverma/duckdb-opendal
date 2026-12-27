# MiniDFS test cluster copied from Kimahriman/hdfs-native (`rust/hdfs-native/minidfs`)
# and extended with `--proxy` so it runs on bridge networking with ephemeral host ports.

FROM maven:3.9-eclipse-temurin-17@sha256:1a352420f7aba21f5ad08df31bab55f74c013fb491f1ae8ab1dd7ff9ed698584 AS build
WORKDIR /build
COPY pom.xml .
RUN mvn -q dependency:copy-dependencies -DoutputDirectory=lib
COPY src src
RUN mvn -q compile

FROM eclipse-temurin:17-jre@sha256:7b3f930567d8ba7b2abb76dda6a57a4ee8d626e561358e59913dd10a86284acf
WORKDIR /minidfs
COPY --from=build /build/lib lib
COPY --from=build /build/target/classes classes
# core-site.xml is written once the cluster and proxies are ready.
HEALTHCHECK --interval=2s --retries=150 CMD grep -q '</configuration>' target/test/core-site.xml
ENTRYPOINT ["java", "-cp", "classes:lib/*", "main.Main"]
