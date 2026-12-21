import type { OcrColor } from "$lib/bindings/OcrColor";
import type { OcrRect } from "$lib/bindings/OcrRect";

const COLOR_TOLERANCE = 20;
const HEIGHT_BASE_MAX_RATIO = 1.50;
const HEIGHT_CROSS_MAX_RATIO = 1.30;
const LOG_HEIGHT_BASE_TOLERANCE = Math.log(HEIGHT_BASE_MAX_RATIO);
const X_TOLERANCE = 0.12;
const CROSS_REGION_COOCCURRENCE = 0.5;
const MAIN_SUPPORT_RATIO = 0.15;

type Lab = [number, number, number];

export type OcrClusterLine = {
    cueIndex: number;
    rect: OcrRect;
    regionIndex: number;
    insideAnchor: boolean;
};

export type OcrClusterResult = {
    /** Per input line: >= 0 main cluster style index, or -1 for the single extra bucket. */
    lineStyles: number[];
    mainClusterCount: number;
    hasExtra: boolean;
};

type LineFeature = {
    index: number;
    cueIndex: number;
    region: number;
    centerX: number;
    centerY: number;
    height: number;
    color: Lab | null;
};

type ClusterSummary = {
    lines: number[];
    cueIndices: Set<number>;
    meanX: number;
    meanY: number;
    meanHeight: number;
    meanLab: Lab;
    labCount: number;
};

type BaseCluster = {
    region: number;
    lines: number[];
    cueIndices: Set<number>;
    count: number;
    xSum: number;
    ySum: number;
    heightLogSum: number;
    heightCount: number;
    labSum: Lab;
    labCount: number;
};

function srgbToLinear(channel: number): number {
    const n = channel / 255;
    return n <= 0.04045 ? n / 12.92 : ((n + 0.055) / 1.055) ** 2.4;
}

function rgbToLab(color: OcrColor): Lab {
    const r = srgbToLinear(color.r);
    const g = srgbToLinear(color.g);
    const b = srgbToLinear(color.b);
    const x = (r * 0.4124564 + g * 0.3575761 + b * 0.1804375) / 0.95047;
    const y = (r * 0.2126729 + g * 0.7151522 + b * 0.0721750) / 1.08883;
    const z = (r * 0.0193339 + g * 0.1191920 + b * 0.9503041) / 1.08883;
    const f = (t: number) => (t > 0.008856 ? Math.cbrt(t) : 7.787 * t + 16 / 116);
    const fx = f(x);
    const fy = f(y);
    const fz = f(z);
    return [116 * fy - 16, 500 * (fx - fy), 200 * (fy - fz)];
}

function labDistance(a: Lab, b: Lab): number {
    const dl = a[0] - b[0];
    const da = a[1] - b[1];
    const db = a[2] - b[2];
    return Math.sqrt(dl * dl + da * da + db * db);
}

function buildFeature(line: OcrClusterLine, index: number): LineFeature {
    const rect = line.rect;
    const impression = rect.impression ?? null;
    return {
        index,
        cueIndex: line.cueIndex,
        region: line.regionIndex,
        centerX: rect.x + rect.width * 0.5,
        centerY: rect.y + rect.height * 0.5,
        height: rect.height,
        color: impression ? rgbToLab(impression.color) : null,
    };
}

function meanLab(sum: Lab, count: number): Lab {
    return [sum[0] / count, sum[1] / count, sum[2] / count];
}

function compatibilityDistance(feature: LineFeature, cluster: BaseCluster): number | null {
    if (feature.region !== cluster.region) return null;
    if ((feature.color === null) !== (cluster.labCount === 0)) return null;
    const meanX = cluster.xSum / cluster.count;
    const dx = Math.abs(feature.centerX - meanX);
    if (dx > X_TOLERANCE) return null;
    let distance = (dx / X_TOLERANCE) ** 2 * 0.25;

    if (feature.color && cluster.labCount > 0) {
        const de = labDistance(feature.color, meanLab(cluster.labSum, cluster.labCount));
        if (de > COLOR_TOLERANCE) return null;
        distance += (de / COLOR_TOLERANCE) ** 2;

        const meanHeight = Math.exp(cluster.heightLogSum / cluster.heightCount);
        const logRatio = Math.abs(Math.log(feature.height / meanHeight));
        if (logRatio > LOG_HEIGHT_BASE_TOLERANCE) return null;
        distance += (logRatio / LOG_HEIGHT_BASE_TOLERANCE) ** 2 * 0.6;
    }
    return distance;
}

function addFeatureToCluster(cluster: BaseCluster, feature: LineFeature) {
    cluster.lines.push(feature.index);
    cluster.cueIndices.add(feature.cueIndex);
    cluster.count += 1;
    cluster.xSum += feature.centerX;
    cluster.ySum += feature.centerY;
    if (feature.color) {
        cluster.labSum[0] += feature.color[0];
        cluster.labSum[1] += feature.color[1];
        cluster.labSum[2] += feature.color[2];
        cluster.labCount += 1;
        cluster.heightLogSum += Math.log(Math.max(feature.height, 1e-4));
        cluster.heightCount += 1;
    }
}

function createCluster(feature: LineFeature): BaseCluster {
    const cluster: BaseCluster = {
        region: feature.region,
        lines: [],
        cueIndices: new Set(),
        count: 0,
        xSum: 0,
        ySum: 0,
        heightLogSum: 0,
        heightCount: 0,
        labSum: [0, 0, 0],
        labCount: 0,
    };
    addFeatureToCluster(cluster, feature);
    return cluster;
}

function summarizeCluster(cluster: BaseCluster, features: readonly LineFeature[]): ClusterSummary {
    const lines = cluster.lines;
    let xSum = 0;
    let ySum = 0;
    let heightLogSum = 0;
    let labSum: Lab = [0, 0, 0];
    let labCount = 0;
    for (const index of lines) {
        const feature = features[index];
        if (!feature) continue;
        xSum += feature.centerX;
        ySum += feature.centerY;
        if (feature.color) {
            labSum[0] += feature.color[0];
            labSum[1] += feature.color[1];
            labSum[2] += feature.color[2];
            labCount += 1;
            heightLogSum += Math.log(Math.max(feature.height, 1e-4));
        }
    }
    const count = Math.max(1, lines.length);
    return {
        lines,
        cueIndices: cluster.cueIndices,
        meanX: xSum / count,
        meanY: ySum / count,
        meanHeight: labCount > 0 ? Math.exp(heightLogSum / labCount) : 0,
        meanLab: labCount > 0 ? meanLab(labSum, labCount) : [0, 0, 0],
        labCount,
    };
}

function clustersCanMerge(a: ClusterSummary, b: ClusterSummary): boolean {
    if (a.labCount === 0 || b.labCount === 0) return false;
    if (Math.abs(a.meanX - b.meanX) > X_TOLERANCE) return false;
    if (labDistance(a.meanLab, b.meanLab) > COLOR_TOLERANCE) return false;
    const heightRatio = Math.max(a.meanHeight, b.meanHeight) / Math.max(Math.min(a.meanHeight, b.meanHeight), 1e-4);
    if (heightRatio > HEIGHT_CROSS_MAX_RATIO) return false;
    const maxHeight = Math.max(a.meanHeight, b.meanHeight);
    if (Math.abs(a.meanY - b.meanY) > Math.max(0.08, maxHeight * 5)) return false;
    let intersection = 0;
    for (const cue of a.cueIndices) {
        if (b.cueIndices.has(cue)) intersection += 1;
    }
    const minSupport = Math.min(a.cueIndices.size, b.cueIndices.size);
    return intersection >= 1 && intersection >= minSupport * CROSS_REGION_COOCCURRENCE;
}

export function clusterOcrLines(
    lines: readonly OcrClusterLine[],
    regionStyleKeys?: readonly number[],
): OcrClusterResult {
    const lineStyles = new Array<number>(lines.length).fill(-1);
    const features = lines.map((line, index) => buildFeature(line, index));

    // Lines outside all anchors go directly to the single EXTRA bucket.
    const candidateIndices: number[] = [];
    for (let i = 0; i < lines.length; i++) {
        if (lines[i]!.insideAnchor && lines[i]!.regionIndex >= 0) candidateIndices.push(i);
    }
    if (candidateIndices.length === 0) {
        return { lineStyles, mainClusterCount: 0, hasExtra: lines.length > 0 };
    }

    // Stage 1: group by appearance + placement within the same anchor region.
    const baseClusters: BaseCluster[] = [];
    for (const featureIndex of candidateIndices) {
        const feature = features[featureIndex]!;
        let bestCluster: BaseCluster | null = null;
        let bestDistance = Number.POSITIVE_INFINITY;
        for (const cluster of baseClusters) {
            const distance = compatibilityDistance(feature, cluster);
            if (distance !== null && distance < bestDistance) {
                bestDistance = distance;
                bestCluster = cluster;
            }
        }
        if (bestCluster) addFeatureToCluster(bestCluster, feature);
        else baseClusters.push(createCluster(feature));
    }

    // Stage 2: merge matching stacked bands (e.g. wrapped multi-line subtitles).
    const parent = baseClusters.map((_, index) => index);
    const find = (x: number): number => {
        let root = x;
        while (parent[root] !== root) root = parent[root]!;
        let cur = x;
        while (parent[cur] !== cur) {
            const next = parent[cur]!;
            parent[cur] = root;
            cur = next;
        }
        return root;
    };
    const union = (a: number, b: number) => {
        const ra = find(a);
        const rb = find(b);
        if (ra !== rb) parent[rb] = ra;
    };
    const summaries = baseClusters.map((cluster) => summarizeCluster(cluster, features));
    for (let i = 0; i < baseClusters.length; i++) {
        for (let j = i + 1; j < baseClusters.length; j++) {
            const regionA = baseClusters[i]!.region;
            const regionB = baseClusters[j]!.region;
            if (regionA === regionB) continue;
            if (regionStyleKeys && regionStyleKeys[regionA] !== regionStyleKeys[regionB]) continue;
            if (clustersCanMerge(summaries[i]!, summaries[j]!)) union(i, j);
        }
    }

    const mergedGroups = new Map<number, BaseCluster>();
    for (let i = 0; i < baseClusters.length; i++) {
        const root = find(i);
        const base = baseClusters[i]!;
        const existing = mergedGroups.get(root);
        if (!existing) {
            mergedGroups.set(root, {
                ...base,
                lines: [...base.lines],
                cueIndices: new Set(base.cueIndices),
            });
        } else {
            for (const lineIdx of base.lines) existing.lines.push(lineIdx);
            for (const cue of base.cueIndices) existing.cueIndices.add(cue);
        }
    }
    const finalClusters = [...mergedGroups.values()].map((cluster) =>
        summarizeCluster(cluster, features));

    // Stage 3: low-support clusters inside anchors are background text; collapse into EXTRA.
    const maxSupport = finalClusters.reduce((max, c) => Math.max(max, c.cueIndices.size), 0);
    const mainClusters: ClusterSummary[] = [];
    for (const cluster of finalClusters) {
        if (cluster.cueIndices.size < maxSupport * MAIN_SUPPORT_RATIO) continue;
        mainClusters.push(cluster);
    }
    mainClusters.sort((a, b) =>
        a.meanY - b.meanY || a.meanX - b.meanX || b.cueIndices.size - a.cueIndices.size);

    for (const [styleIndex, cluster] of mainClusters.entries()) {
        for (const lineIndex of cluster.lines) lineStyles[lineIndex] = styleIndex;
    }

    return {
        lineStyles,
        mainClusterCount: mainClusters.length,
        hasExtra: lineStyles.some((style) => style < 0),
    };
}
