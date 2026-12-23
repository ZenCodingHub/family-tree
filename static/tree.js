// =========================================================================
// 1. Dataset & Layout Constants
// Data is loaded live from GET /tree/full (same shape as the example).
// =========================================================================
const CARD_W = 240;
const CARD_H = 82;
const SPOUSE_GAP = 44;
const SIBLING_GAP = 56;
const GEN_GAP = 128; // Extra vertical headroom so staggered family buses never overlap cards
const LINE_COLOR = "#8b8578";

document.addEventListener("DOMContentLoaded", async () => {
  let res;
  try {
    res = await fetch("/tree/full");
  } catch (err) {
    console.error("Failed to load /tree/full", err);
    return;
  }
  if (!res.ok) {
    console.error("GET /tree/full failed:", res.status);
    return;
  }
  const rawData = await res.json();

  // =========================================================================
  // 2. Graph Indexing & Styling Helpers
  // =========================================================================
  const nodeMap = new Map();
  const familiesMap = new Map();
  const linkedIds = new Set();
  const parentsMap = new Map();
  const childrenMap = new Map();
  const spousesMap = new Map();

  rawData.nodes.forEach((n) => {
    nodeMap.set(n.id, { ...n, missing: false });
    familiesMap.set(n.id, new Set());
    parentsMap.set(n.id, new Set());
    childrenMap.set(n.id, new Set());
    spousesMap.set(n.id, new Set());
  });

  rawData.relationships.forEach((r) => {
    linkedIds.add(r.a);
    linkedIds.add(r.b);
    [r.a, r.b].forEach((id) => {
      if (!nodeMap.has(id)) {
        nodeMap.set(id, {
          id,
          name: id,
          sex: "U",
          birth: "",
          age: "",
          deceased: false,
          married: false,
          link: "",
          missing: true,
        });
      }
      if (!familiesMap.has(id)) familiesMap.set(id, new Set());
      if (!parentsMap.has(id)) parentsMap.set(id, new Set());
      if (!childrenMap.has(id)) childrenMap.set(id, new Set());
      if (!spousesMap.has(id)) spousesMap.set(id, new Set());
      if (r.family_id) familiesMap.get(id).add(r.family_id);
    });

    if (r.kind === "spouse_of") {
      spousesMap.get(r.a).add(r.b);
      spousesMap.get(r.b).add(r.a);
    } else if (r.kind === "parent_of") {
      childrenMap.get(r.a).add(r.b);
      parentsMap.get(r.b).add(r.a);
    }
  });

  const unlinkedNodes = rawData.nodes.filter((n) => !linkedIds.has(n.id));

  function getAccentColor(d) {
    if (d.missing) return "#a8a29e";
    if (d.sex === "M") return "#4a7c9b";
    if (d.sex === "F") return "#b86b77";
    if (d.sex === "X") return "#7d5ba6"; // non-binary: purple
    return "#3b7a2a"; // unknown: green
  }

  function getAvatarBg(d) {
    if (d.missing) return "#f5f5f4";
    if (d.sex === "M") return "#e6eff5";
    if (d.sex === "F") return "#f6e7ea";
    if (d.sex === "X") return "#efe9f6";
    return "#eef4ec";
  }

  const PERSON_SILHOUETTE =
    "M12 12c2.21 0 4-1.79 4-4s-1.79-4-4-4-4 1.79-4 4 1.79 4 4 4zm0 2c-2.67 0-8 1.34-8 4v2h16v-2c0-2.66-5.33-4-8-4z";
  const UNKNOWN_OUTLINE = "M9.09 9a3 3 0 015.83 1c0 2-3 3-3 3m.08 4h.01";

  // Filled person silhouette for M/F/X; stroked question-mark outline for unknown/missing.
  function getSilhouettePath(sex) {
    return sex === "M" || sex === "F" || sex === "X"
      ? PERSON_SILHOUETTE
      : UNKNOWN_OUTLINE;
  }

  // Non-unknown sexes render as a solid filled silhouette.
  function isFilledSilhouette(sex) {
    return sex === "M" || sex === "F" || sex === "X";
  }

  function getDatesLine(d) {
    if (d.missing) return d.id;
    const parts = [];
    if (d.birth) parts.push(d.birth);
    if (d.age) parts.push(`age ${d.age}`);
    if (d.deceased) parts.push("Dec.");
    return parts.length ? parts.join(" · ") : d.id;
  }

  // =========================================================================
  // 3. DOM References (Initialized Before Render)
  // =========================================================================
  const container = document.getElementById("tree-container");
  const starterSelect = document.getElementById("starter-select");
  const sidebar = document.getElementById("profile-sidebar");
  const drawer = document.getElementById("unlinked-drawer");
  const unlinkedGrid = document.getElementById("unlinked-grid");

  // Small screens: the sidebar overlays the tree, so a dimmed backdrop is
  // inserted behind it and closes the panel when tapped. On desktop the
  // sidebar is an inline column and the backdrop stays unused (CSS-hidden).
  const mqOverlay = window.matchMedia("(max-width: 991.98px)");
  const sidebarBackdrop = document.createElement("div");
  sidebarBackdrop.className = "tree-sidebar-backdrop d-none";
  function applySidebarMode() {
    const open = !sidebar.classList.contains("sidebar-hidden");
    if (!mqOverlay.matches || !open) {
      sidebarBackdrop.classList.add("d-none");
      return;
    }
    sidebar.after(sidebarBackdrop);
    sidebarBackdrop.classList.remove("d-none");
  }
  mqOverlay.addEventListener("change", applySidebarMode);
  sidebarBackdrop.addEventListener("click", () => closeProfileSidebar());

  // Sort for starter dropdown (and fallback starter selection)
  const allSortedNodes = Array.from(nodeMap.values()).sort((a, b) => {
    if (a.missing !== b.missing) return a.missing ? 1 : -1;
    return a.name.localeCompare(b.name);
  });

  // Starter ID: URL (?id=...), else the base person injected by the server,
  // else first sorted node.
  const urlParams = new URLSearchParams(window.location.search);
  const requestedId = urlParams.get("id");
  const cfg = document.getElementById("tree-config");
  const windowBasePersonId = cfg ? cfg.dataset.basePerson || "" : "";
  const defaultStarterId =
    requestedId && nodeMap.has(requestedId)
      ? requestedId
      : windowBasePersonId && nodeMap.has(windowBasePersonId)
        ? windowBasePersonId
        : allSortedNodes[0].id;
  let starterId = defaultStarterId;
  let visibleIds = new Set([starterId]);
  let currentSidebarId = null;
  let hoveredPersonId = null;
  // Person whose connector glow stays on after the pointer leaves (selected by
  // clicking their card). Cleared when another card is selected or the sidebar
  // is closed; re-applied after every re-render.
  let pinnedGlowId = null;

  // Populate Starter ID dropdown (bootstrap-select live search is initialized
  // on DOMContentLoaded by app.js, after these options are added).
  allSortedNodes.forEach((p) => {
    const opt = document.createElement("option");
    opt.value = p.id;
    opt.textContent = p.missing
      ? `${p.id} (Placeholder)`
      : `${p.name} (${p.id})`;
    if (p.id === starterId) opt.selected = true;
    starterSelect.appendChild(opt);
  });
  // app.js already initialized select.selectpickers on DOMContentLoaded, before
  // these options existed; rebuild the widget so its search index is populated.
  $(starterSelect).selectpicker("refresh");

  // =========================================================================
  // 4. D3 SVG Setup, Layout & Hover Glow Logic
  // =========================================================================
  const svg = d3.select("#tree-svg");
  const rootG = svg.append("g");

  const zoom = d3
    .zoom()
    .scaleExtent([0.25, 2.2])
    .on("zoom", (event) => {
      rootG.attr("transform", event.transform);
    });

  svg.call(zoom);

  const defs = svg.append("defs");
  // Clip shape matching the person card's rounded rect, so decorations that
  // sit flush against the card edge (e.g. the sex-coloured accent strip)
  // never poke out past the rounded corners.
  defs
    .append("clipPath")
    .attr("id", "card-clip")
    .append("rect")
    .attr("width", CARD_W)
    .attr("height", CARD_H)
    .attr("rx", 10);
  defs
    .append("filter")
    .attr("id", "card-shadow")
    .attr("x", "-10%")
    .attr("y", "-10%")
    .attr("width", "120%")
    .attr("height", "130%")
    .append("feDropShadow")
    .attr("dx", 0)
    .attr("dy", 2)
    .attr("stdDeviation", 4)
    .attr("flood-color", "#1c1917")
    .attr("flood-opacity", 0.08);

  const genLabelGroup = rootG.append("g").attr("class", "gen-labels");
  const lineGroup = rootG.append("g").attr("class", "connectors");
  const cardGroup = rootG.append("g").attr("class", "cards");
  let cards = cardGroup.selectAll("g.person-card");

  function applyHoverGlow(personId) {
    hoveredPersonId = personId;
    const lines = lineGroup.selectAll(".connector-line");

    if (!personId) {
      lines
        .classed("dimmed", false)
        .classed("glow-parent", false)
        .classed("glow-child", false)
        .classed("glow-spouse", false);
      return;
    }

    const parents = parentsMap.get(personId) || new Set();
    const children = childrenMap.get(personId) || new Set();
    const spouses = spousesMap.get(personId) || new Set();

    lines.each(function () {
      const el = d3.select(this);
      const kind = el.attr("data-kind");
      const pIds = (el.attr("data-parents") || "").split(",").filter(Boolean);
      const cIds = (el.attr("data-children") || "").split(",").filter(Boolean);
      const sIds = (el.attr("data-spouses") || "").split(",").filter(Boolean);

      let glowClass = null;
      if (kind === "spouse") {
        if (
          sIds.includes(personId) ||
          spouses.has(sIds[0]) ||
          spouses.has(sIds[1])
        ) {
          if (sIds.includes(personId)) glowClass = "glow-spouse";
        }
      } else if (kind === "parent-bus") {
        // Hovering a child: glow lines connecting its parents to it
        if (cIds.includes(personId)) glowClass = "glow-parent";
        // Hovering a parent: glow lines connecting it to its children
        else if (pIds.includes(personId)) glowClass = "glow-child";
      }

      el.classed("glow-parent", glowClass === "glow-parent")
        .classed("glow-child", glowClass === "glow-child")
        .classed("glow-spouse", glowClass === "glow-spouse")
        .classed("dimmed", !glowClass);
    });

    // Re-append glowing segments last so they paint above the dimmed ones:
    // SVG has no z-index, and dimmed lines are opaque (so overlaps stay
    // uniform) — without raising, a dimmed line crossing a glowing trunk
    // would visibly chop it.
    lines.each(function () {
      const el = d3.select(this);
      if (el.classed("glow-parent") || el.classed("glow-child") || el.classed("glow-spouse")) {
        this.parentNode.appendChild(this);
      }
    });
  }

  function setStarter(id, fit = true) {
    if (!nodeMap.has(id)) return;

    starterId = id;
    visibleIds = new Set([starterId]);

    $(starterSelect).selectpicker("val", id);

    renderTree(fit);
  }

  function expandGroup(id, group) {
    const targetSet =
      group === "parents"
        ? parentsMap.get(id)
        : group === "spouses"
          ? spousesMap.get(id)
          : childrenMap.get(id);
    if (!targetSet || targetSet.size === 0) return;

    let allVisible = true;
    targetSet.forEach((nid) => {
      if (!visibleIds.has(nid)) allVisible = false;
    });

    if (allVisible) {
      targetSet.forEach((nid) => {
        if (nid !== starterId) visibleIds.delete(nid);
      });
    } else {
      targetSet.forEach((nid) => visibleIds.add(nid));
    }
    renderTree(false);
  }

  function expandAllConnected() {
    const queue = [starterId];
    const visited = new Set([starterId]);
    while (queue.length) {
      const cur = queue.shift();
      const neighbors = [
        ...(parentsMap.get(cur) || []),
        ...(spousesMap.get(cur) || []),
        ...(childrenMap.get(cur) || []),
      ];
      neighbors.forEach((n) => {
        if (!visited.has(n)) {
          visited.add(n);
          queue.push(n);
        }
      });
    }
    visibleIds = visited;
    renderTree(true);
  }

  function computeRelativeLayout() {
    const genMap = new Map();
    genMap.set(starterId, 0);
    const queue = [starterId];

    // Expand parents FIRST (LIFO order). With BFS alone, a child reached via
    // an unrelated branch could claim its generation before its own parent is
    // placed, dragging whole sibling sets off their family's row. Processing
    // parents first anchors every child directly under its parents' family.
    while (queue.length) {
      const cur = queue.shift();
      const g = genMap.get(cur);

      const takeParents = () =>
        (parentsMap.get(cur) || []).forEach((p) => {
          if (visibleIds.has(p) && !genMap.has(p)) {
            genMap.set(p, g - 1);
            queue.unshift(p);
          }
        });
      const takeSpouses = () =>
        (spousesMap.get(cur) || []).forEach((s) => {
          if (visibleIds.has(s) && !genMap.has(s)) {
            genMap.set(s, g);
            queue.unshift(s);
          }
        });
      const takeChildren = () =>
        (childrenMap.get(cur) || []).forEach((c) => {
          if (visibleIds.has(c) && !genMap.has(c)) {
            genMap.set(c, g + 1);
            queue.push(c);
          }
        });

      // Order matters: ancestors/spouses claim slots before descendants.
      takeParents();
      takeSpouses();
      takeChildren();
    }

    visibleIds.forEach((id) => {
      if (!genMap.has(id)) genMap.set(id, 0);
    });

    const minGen = Math.min(...Array.from(genMap.values()));
    const layers = new Map();
    genMap.forEach((g, id) => {
      const ng = g - minGen;
      if (!layers.has(ng)) layers.set(ng, []);
      layers.get(ng).push(id);
    });

    const posMap = new Map();
    const sortedGens = Array.from(layers.keys()).sort((a, b) => a - b);

    sortedGens.forEach((ng) => {
      const ids = layers.get(ng);
      const ordered = [];
      const placed = new Set();

      ids.forEach((id) => {
        if (placed.has(id)) return;
        ordered.push(id);
        placed.add(id);
        (spousesMap.get(id) || []).forEach((s) => {
          if (ids.includes(s) && !placed.has(s)) {
            ordered.push(s);
            placed.add(s);
          }
        });
      });

      let totalW = 0;
      ordered.forEach((id, idx) => {
        totalW += CARD_W;
        if (idx < ordered.length - 1) {
          const nextId = ordered[idx + 1];
          totalW += spousesMap.get(id)?.has(nextId) ? SPOUSE_GAP : SIBLING_GAP;
        }
      });

      let curX = -totalW / 2;
      const y = ng * (CARD_H + GEN_GAP);
      ordered.forEach((id, idx) => {
        posMap.set(id, { x: curX, y, gen: ng + 1 });
        curX += CARD_W;
        if (idx < ordered.length - 1) {
          const nextId = ordered[idx + 1];
          curX += spousesMap.get(id)?.has(nextId) ? SPOUSE_GAP : SIBLING_GAP;
        }
      });
    });

    return { posMap, sortedGens };
  }

  function drawLine(x1, y1, x2, y2, strokeWidth, color, meta) {
    lineGroup
      .append("line")
      .attr("class", "connector-line")
      .attr("x1", x1)
      .attr("y1", y1)
      .attr("x2", x2)
      .attr("y2", y2)
      .attr("stroke", color)
      .attr("stroke-width", strokeWidth)
      .attr("stroke-linecap", "round")
      .attr("data-kind", meta.kind)
      .attr("data-parents", (meta.parents || []).join(","))
      .attr("data-children", (meta.children || []).join(","))
      .attr("data-spouses", (meta.spouses || []).join(","));
  }

  function addExpandBadge(parentG, cx, cy, label, onClickFn) {
    const w = Math.max(38, label.length * 6.5 + 14);
    const b = parentG
      .append("g")
      .attr("class", "expand-badge")
      .attr("transform", `translate(${cx}, ${cy})`)
      .on("click", (event) => {
        event.stopPropagation();
        onClickFn();
      });
    b.append("rect")
      .attr("x", -w / 2)
      .attr("y", -10)
      .attr("width", w)
      .attr("height", 20)
      .attr("rx", 10)
      .attr("fill", "#ffffff")
      .attr("stroke", "#3b7a2a")
      .attr("stroke-width", 1.5);
    b.append("text")
      .attr("text-anchor", "middle")
      .attr("dominant-baseline", "central")
      .attr("font-size", "10px")
      .attr("font-weight", "600")
      .attr("fill", "#3b7a2a")
      .text(label);
  }

  function renderTree(shouldFit = true) {
    genLabelGroup.selectAll("*").remove();
    lineGroup.selectAll("*").remove();
    cardGroup.selectAll("*").remove();

    const { posMap, sortedGens } = computeRelativeLayout();
    const positionedNodes = [];
    posMap.forEach((pos, id) => {
      const node = nodeMap.get(id);
      if (!node) return;
      const badge = id === starterId ? "Starter" : `Gen ${pos.gen}`;
      positionedNodes.push({
        ...node,
        x: pos.x,
        y: pos.y,
        gen: pos.gen,
        badge,
      });
    });

    const minX = positionedNodes.length
      ? Math.min(...positionedNodes.map((d) => d.x))
      : 0;
    sortedGens.forEach((ng) => {
      const y = ng * (CARD_H + GEN_GAP) + CARD_H / 2;
      genLabelGroup
        .append("text")
        .attr("x", minX - 48)
        .attr("y", y)
        .attr("text-anchor", "end")
        .attr("dominant-baseline", "central")
        .attr("font-size", "11px")
        .attr("font-weight", "700")
        .attr("fill", "#a8a29e")
        .text(`GEN ${ng + 1}`);
    });

    document.getElementById("header-stats").textContent =
      `Showing ${positionedNodes.length} of ${nodeMap.size} people · ${sortedGens.length} generation${sortedGens.length === 1 ? "" : "s"}`;

    // Spouse connector lines
    const drawnSpouses = new Set();
    rawData.relationships.forEach((r) => {
      if (r.kind !== "spouse_of") return;
      if (!posMap.has(r.a) || !posMap.has(r.b)) return;
      const pa = posMap.get(r.a);
      const pb = posMap.get(r.b);
      const key = [r.a, r.b].sort().join("|");
      if (drawnSpouses.has(key)) return;
      drawnSpouses.add(key);

      const left = pa.x < pb.x ? pa : pb;
      const right = pa.x < pb.x ? pb : pa;
      const yMid = left.y + CARD_H / 2;
      const meta = { kind: "spouse", spouses: [r.a, r.b] };
      drawLine(
        left.x + CARD_W,
        yMid - 2.5,
        right.x,
        yMid - 2.5,
        1.8,
        "#b86b77",
        meta,
      );
      drawLine(
        left.x + CARD_W,
        yMid + 2.5,
        right.x,
        yMid + 2.5,
        1.8,
        "#b86b77",
        meta,
      );
    });

    // Group visible parent_of edges by family unit
    const familyGroups = new Map();
    rawData.relationships.forEach((r) => {
      if (r.kind !== "parent_of") return;
      if (!posMap.has(r.a) || !posMap.has(r.b)) return;
      const famKey = r.family_id || `P_${r.a}`;
      if (!familyGroups.has(famKey)) {
        familyGroups.set(famKey, { parents: new Set(), children: new Set() });
      }
      familyGroups.get(famKey).parents.add(r.a);
      familyGroups.get(famKey).children.add(r.b);
    });

    // Bucket by generation transition & stagger bus Y coordinates
    const rowBuckets = new Map();
    familyGroups.forEach((group, famKey) => {
      const parentIds = Array.from(group.parents);
      const childIds = Array.from(group.children);
      const pPositions = parentIds.map((id) => posMap.get(id));
      const cPositions = childIds.map((id) => posMap.get(id));
      const parentGen = Math.max(...pPositions.map((p) => p.gen));
      const childGen = Math.min(...cPositions.map((c) => c.gen));
      const bucketKey = `${parentGen}->${childGen}`;
      if (!rowBuckets.has(bucketKey)) rowBuckets.set(bucketKey, []);
      rowBuckets
        .get(bucketKey)
        .push({ famKey, parentIds, childIds, pPositions, cPositions });
    });

    // drawPath helper: SVG path element reusing the connector styling/hover attrs
    function drawPath(d, strokeWidth, color, meta) {
      lineGroup
        .append("path")
        .attr("class", "connector-line")
        .attr("d", d)
        .attr("fill", "none")
        .attr("stroke", color)
        .attr("stroke-width", strokeWidth)
        .attr("stroke-linecap", "round")
        .attr("data-kind", meta.kind)
        .attr("data-parents", (meta.parents || []).join(","))
        .attr("data-children", (meta.children || []).join(","))
        .attr("data-spouses", (meta.spouses || []).join(","));
    }

    rowBuckets.forEach((groups) => {
      // Merge groups that describe the same family into ONE unit, so a child
      // is drawn once instead of stacking parallel elbows from each FAM
      // record that lists it. Two duplication patterns get merged:
      //  * identical parent AND child sets — the couple owns several FAM
      //    records (imported GEDs / older save bugs);
      //  * overlapping child sets — e.g. one kid listed both in a solo-parent
      //    family and in the couple's family; the units fold together and the
      //    combined bus hangs every shared child off the full parent set.
      const childKey = (ids) => ids.slice().sort().join("|");
      const units = [];
      groups.forEach((g) => {
        let u = units.find(
          (x) =>
            childKey(x.parentIds) === childKey(g.parentIds) &&
            childKey(x.children) === childKey(g.childIds),
        );
        if (!u) {
          const gSet = new Set(g.childIds);
          const overlapLen = (x) => x.children.filter((c) => gSet.has(c)).length;
          // A unit absorbs this group when it already owns all of this
          // group's children (e.g. a solo-parent FAM folding into the
          // couple's full FAM, or vice versa depending on arrival order).
          // Prefer the smallest such unit, then the largest overlap, so
          // minimal duplicate families collapse instead of stacking a
          // parallel bus per record.
          u = units
            .filter((x) => overlapLen(x) === g.childIds.length)
            .sort(
              (a, b) =>
                a.children.length - b.children.length ||
                overlapLen(b) - overlapLen(a),
            )[0];
        }
        if (u) {
          u.famKeys.push(g.famKey);
          g.parentIds.forEach((pid) => {
            if (!u.parentIds.includes(pid)) u.parentIds.push(pid);
          });
          g.pPositions.forEach((p) => {
            if (!u.pPositions.includes(p)) u.pPositions.push(p);
          });
          g.childIds.forEach((cid, i) => {
            if (!u.children.includes(cid)) {
              u.children.push(cid);
              u.cPositions.push(g.cPositions[i]);
            }
          });
          return;
        }
        units.push({
          famKeys: [g.famKey],
          parentIds: [...g.parentIds],
          pPositions: [...g.pPositions],
          // Keep child ids alongside positions so connector metadata (and
          // the hover glow) can reference each child after merging.
          children: [...g.childIds],
          cPositions: [...g.cPositions],
        });
      });

      const unitsList = units;
      unitsList.sort(
        (a, b) =>
          Math.min(...a.pPositions.map((p) => p.x)) -
          Math.min(...b.pPositions.map((p) => p.x)),
      );
      const count = unitsList.length;
      unitsList.forEach((u, idx) => {
        const pBottomY = Math.max(...u.pPositions.map((p) => p.y + CARD_H));
        const cTopY = Math.min(...u.cPositions.map((c) => c.y));
        const pCenterX =
          u.pPositions.length >= 2
            ? (Math.min(...u.pPositions.map((p) => p.x)) +
              Math.max(...u.pPositions.map((p) => p.x + CARD_W))) /
            2
            : u.pPositions[0].x + CARD_W / 2;
        const pStartY =
          u.pPositions.length >= 2
            ? u.pPositions[0].y + CARD_H / 2 + 2.5
            : pBottomY;

        const gapSpan = Math.max(24, cTopY - pBottomY);
        const busY = pBottomY + ((idx + 1) / (count + 1)) * gapSpan;

        // Shared trunk from the parents down to this unit's bus level.
        const trunkMeta = {
          kind: "parent-bus",
          parents: u.parentIds,
          children: u.children,
          families: u.famKeys,
        };
        drawLine(pCenterX, pStartY, pCenterX, busY, 2, LINE_COLOR, trunkMeta);

        // Per-child connectors: each child gets ONE dedicated orthogonal
        // elbow — a short vertical stub from the bus level, a horizontal leg
        // toward its card, then a vertical drop meeting the card's top edge.
        // Every segment belongs to exactly one child, so the hover glow traces
        // precisely that child's link. Children are routed by distance from
        // the trunk: the farther a child sits from pCenterX, the shallower its
        // horizontal leg. That keeps horizontals strictly above the drop
        // columns of nearer siblings, so connectors never cross; collinear
        // stub overlaps along the trunk read as one continuous bus instead.
        const sortedIdx = u.cPositions
          .map((c, i) => ({ c, i, dx: Math.abs(c.x + CARD_W / 2 - pCenterX) }))
          .sort((a, b) => b.dx - a.dx);
        sortedIdx.forEach(({ c, i }, rank) => {
          const cx = c.x + CARD_W / 2;
          const childMeta = {
            kind: "parent-bus",
            parents: u.parentIds,
            children: [u.children[i]],
            families: u.famKeys,
          };
          if (Math.abs(cx - pCenterX) < 2) {
            // Child sits directly under the trunk: plain vertical drop.
            drawLine(cx, busY, cx, c.y, 2, LINE_COLOR, childMeta);
          } else {
            // Deeper ranks (nearer children) bend lower, clamped above the card.
            const bendY = Math.min(busY + 12 + rank * 9, c.y - 10);
            drawPath(
              `M ${pCenterX} ${busY} L ${pCenterX} ${bendY} L ${cx} ${bendY} L ${cx} ${c.y}`,
              2,
              LINE_COLOR,
              childMeta,
            );
          }
        });
      });
    });

    // Render Person Cards
    cards = cardGroup
      .selectAll("g.person-card")
      .data(positionedNodes, (d) => d.id)
      .join("g")
      .attr(
        "class",
        (d) => `person-card ${d.id === starterId ? "is-starter" : ""}`,
      )
      .attr("data-id", (d) => d.id)
      .attr("transform", (d) => `translate(${d.x}, ${d.y})`)
      .on("mouseenter", (event, d) => applyHoverGlow(d.id))
      .on("mouseleave", () => applyHoverGlow(pinnedGlowId))
      .on("click", (event, d) => {
        event.stopPropagation();
        // Clicking a card pins its connector glow so it survives the mouseout.
        pinnedGlowId = d.id;
        applyHoverGlow(d.id);
        openProfile(d.id);
      });

    cards
      .append("rect")
      .attr("class", "card-bg")
      .attr("width", CARD_W)
      .attr("height", CARD_H)
      .attr("rx", 10)
      .attr("fill", (d) => (d.missing ? "#fafaf9" : "#ffffff"))
      .attr("stroke", (d) => (d.missing ? "#a8a29e" : "#e5e1d8"))
      .attr("stroke-width", 1.5)
      .attr("stroke-dasharray", (d) => (d.missing ? "5,3" : null))
      .attr("filter", "url(#card-shadow)");

    cards
      .append("rect")
      .attr("x", 0)
      .attr("y", 0)
      .attr("width", 6)
      .attr("height", CARD_H)
      .attr("fill", (d) => getAccentColor(d))
      .attr("clip-path", "url(#card-clip)");

    cards
      .append("circle")
      .attr("cx", 34)
      .attr("cy", CARD_H / 2)
      .attr("r", 20)
      .attr("fill", (d) => getAvatarBg(d))
      .attr("stroke", (d) => getAccentColor(d))
      .attr("stroke-width", 1.5);

    cards
      .append("svg")
      .attr("x", 22)
      .attr("y", CARD_H / 2 - 12)
      .attr("width", 24)
      .attr("height", 24)
      .attr("viewBox", "0 0 24 24")
      .append("path")
      .attr("d", (d) => getSilhouettePath(d.sex))
      .attr("fill", (d) =>
        isFilledSilhouette(d.sex) ? getAccentColor(d) : "none",
      )
      .attr("stroke", (d) =>
        isFilledSilhouette(d.sex) ? "none" : getAccentColor(d),
      )
      .attr("stroke-width", 2)
      .attr("stroke-linecap", "round");

    cards
      .append("text")
      .attr("x", 64)
      .attr("y", 30)
      .attr("font-size", "13px")
      .attr("font-weight", "700")
      .attr("fill", (d) => (d.missing ? "#57534e" : "#1c1917"))
      .text((d) =>
        d.missing
          ? "Unknown / Placeholder"
          : d.name.length > 19
            ? d.name.slice(0, 18) + "…"
            : d.name,
      );

    cards
      .append("text")
      .attr("x", 64)
      .attr("y", 49)
      .attr("font-size", "11px")
      .attr("fill", "#78716c")
      .text((d) => getDatesLine(d));

    const badgeG = cards.append("g").attr("transform", "translate(64, 58)");
    badgeG
      .append("rect")
      .attr("width", (d) => d.badge.length * 6.2 + 14)
      .attr("height", 16)
      .attr("rx", 8)
      .attr("fill", (d) => (d.id === starterId ? "#3b7a2a" : "#f0f5ee"))
      .attr("stroke", (d) => (d.id === starterId ? "#2c5d1f" : "#d1e2cc"));
    badgeG
      .append("text")
      .attr("x", (d) => (d.badge.length * 6.2 + 14) / 2)
      .attr("y", 8.5)
      .attr("text-anchor", "middle")
      .attr("dominant-baseline", "central")
      .attr("font-size", "9.5px")
      .attr("font-weight", "600")
      .attr("fill", (d) => (d.id === starterId ? "#ffffff" : "#3b7a2a"))
      .text((d) => d.badge);

    cards.each(function (d) {
      const g = d3.select(this);
      const hiddenParents = Array.from(parentsMap.get(d.id) || []).filter(
        (id) => !visibleIds.has(id),
      ).length;
      const hiddenSpouses = Array.from(spousesMap.get(d.id) || []).filter(
        (id) => !visibleIds.has(id),
      ).length;
      const hiddenChildren = Array.from(childrenMap.get(d.id) || []).filter(
        (id) => !visibleIds.has(id),
      ).length;

      if (hiddenParents > 0) {
        addExpandBadge(g, CARD_W / 2, -12, `↑ +${hiddenParents}`, () =>
          expandGroup(d.id, "parents"),
        );
      }
      if (hiddenSpouses > 0) {
        addExpandBadge(g, CARD_W + 18, CARD_H / 2, `♥ +${hiddenSpouses}`, () =>
          expandGroup(d.id, "spouses"),
        );
      }
      if (hiddenChildren > 0) {
        addExpandBadge(g, CARD_W / 2, CARD_H + 12, `↓ +${hiddenChildren}`, () =>
          expandGroup(d.id, "children"),
        );
      }
    });

    if (shouldFit) {
      fitToScreen(true);
    }
    // Re-apply the glow after rebuilding SVG classes: prefer whatever is being
    // hovered, else fall back to the pinned selection so it persists across renders.
    if (hoveredPersonId) {
      applyHoverGlow(hoveredPersonId);
    } else if (pinnedGlowId) {
      applyHoverGlow(pinnedGlowId);
    }
  }

  function fitToScreen(animate = true) {
    const cw = container.clientWidth || window.innerWidth;
    const ch = container.clientHeight || window.innerHeight;
    const bounds = rootG.node().getBBox();
    if (!bounds.width || !bounds.height) return;
    const pad = 72;
    const scale = Math.min(
      (cw - pad * 2) / bounds.width,
      (ch - pad * 2) / bounds.height,
      1.15,
    );
    const tx = (cw - bounds.width * scale) / 2 - bounds.x * scale;
    const ty = (ch - bounds.height * scale) / 2 - bounds.y * scale;
    const transform = d3.zoomIdentity.translate(tx, ty).scale(scale);

    if (animate) {
      svg.transition().duration(450).call(zoom.transform, transform);
    } else {
      svg.call(zoom.transform, transform);
    }
  }

  // Toolbar & Zoom Listeners
  // Note: bootstrap-select emits "changed.bs.select" through jQuery.trigger,
  // which does NOT reach native addEventListener listeners — bind via jQuery.
  $(starterSelect).on("changed.bs.select", (e) => {
    const v = e.target.value;
    // setStarter syncs the widget back ("val"), which can re-fire this event;
    // ignore no-op echoes to avoid a render loop.
    if (v && v !== starterId) setStarter(v, true);
  });
  document
    .getElementById("expand-all-btn")
    .addEventListener("click", expandAllConnected);
  document
    .getElementById("collapse-starter-btn")
    .addEventListener("click", () => {
      visibleIds = new Set([starterId]);
      renderTree(false);
    });
  document
    .getElementById("top-reset-view-btn")
    .addEventListener("click", () => fitToScreen(true));
  document
    .getElementById("zoom-in-btn")
    .addEventListener("click", () =>
      svg.transition().duration(250).call(zoom.scaleBy, 1.25),
    );
  document
    .getElementById("zoom-out-btn")
    .addEventListener("click", () =>
      svg.transition().duration(250).call(zoom.scaleBy, 0.8),
    );
  document
    .getElementById("zoom-reset-btn")
    .addEventListener("click", () => fitToScreen(true));

  // =========================================================================
  // 5. Render Unlinked Individuals Drawer
  // =========================================================================
  document.getElementById("unlinked-count").textContent = unlinkedNodes.length;
  document.getElementById("unlinked-btn-text").textContent =
    `Unlinked (${unlinkedNodes.length})`;

  const toggleUnlinkedBtn = document.getElementById("toggle-unlinked-btn");
  const collapseDrawerBtn = document.getElementById("collapse-drawer-btn");
  const unlinkedDot = document.getElementById("unlinked-dot");
  let drawerOpen = true;

  // Hide the drawer and its toggle button entirely when nobody is unlinked.
  if (unlinkedNodes.length === 0) {
    drawer.classList.add("d-none");
    toggleUnlinkedBtn.classList.add("d-none");
  }

  unlinkedNodes.forEach((person) => {
    const card = document.createElement("button");
    card.type = "button";
    card.dataset.id = person.id;
    card.className = "unlinked-card ft-card";

    const accent = getAccentColor(person);
    const avatarBg = getAvatarBg(person);

    card.innerHTML = `
        <span class="ft-card-accent" style="background:${accent}"></span>
        <span class="ft-avatar-circle" style="width:36px;height:36px;background:${avatarBg};border-color:${accent}">
          <svg width="20" height="20" viewBox="0 0 24 24"><path d="${getSilhouettePath(person.sex)}" fill="${isFilledSilhouette(person.sex) ? accent : "none"}" stroke="${isFilledSilhouette(person.sex) ? "none" : accent}" stroke-width="2" stroke-linecap="round" /></svg>
        </span>
        <span class="ft-card-main">
          <span class="ft-card-name-row">
            <span class="ft-card-name">${person.name}</span>
            ${person.deceased ? '<span class="ft-badge-dec">Dec</span>' : ""}
          </span>
          <span class="ft-card-dates">${getDatesLine(person)}</span>
        </span>
      `;
    card.addEventListener("click", () => {
      setStarter(person.id, true);
      openProfile(person.id);
    });
    unlinkedGrid.appendChild(card);
  });

  function setDrawer(open) {
    drawerOpen = open;
    drawer.classList.toggle("d-none", !open);
    toggleUnlinkedBtn.setAttribute("aria-expanded", String(open));
    unlinkedDot.className = open ? "ft-dot ft-dot-green" : "ft-dot ft-dot-gray";
    setTimeout(() => fitToScreen(true), 60);
  }

  toggleUnlinkedBtn.addEventListener("click", () => setDrawer(!drawerOpen));
  collapseDrawerBtn.addEventListener("click", () => setDrawer(false));

  // =========================================================================
  // 6. Slide-Out Profile Sidebar
  // =========================================================================
  function openProfile(id) {
    const person = nodeMap.get(id);
    if (!person) return;
    currentSidebarId = id;

    sidebar.classList.remove("sidebar-hidden");
    applySidebarMode();

    const editBtn = document.getElementById("sb-edit-btn");
    if (editBtn) {
      // Keep the edit link pointing at whoever's profile is open.
      editBtn.href = "/p/" + encodeURIComponent(id) + "/edit";
    }

    const accent = getAccentColor(person);
    const avatarBg = getAvatarBg(person);
    const sbAvatar = document.getElementById("sb-avatar");
    sbAvatar.style.backgroundColor = avatarBg;
    sbAvatar.style.borderColor = accent;
    sbAvatar.innerHTML = `<svg width="28" height="28" viewBox="0 0 24 24"><path d="${getSilhouettePath(person.sex)}" fill="${isFilledSilhouette(person.sex) ? accent : "none"}" stroke="${isFilledSilhouette(person.sex) ? "none" : accent}" stroke-width="2" stroke-linecap="round" /></svg>`;

    const sbName = document.getElementById("sb-name");
    sbName.textContent = person.missing
      ? "Unknown / Placeholder"
      : person.name;
    if (person.missing) {
      // Placeholders have no profile page yet.
      sbName.removeAttribute("href");
      sbName.classList.add("text-body-secondary");
    } else {
      sbName.href = "/p/" + encodeURIComponent(id);
      sbName.classList.remove("text-body-secondary");
    }
    document.getElementById("sb-id").textContent = person.id;

    const pCount = (parentsMap.get(id) || new Set()).size;
    const sCount = (spousesMap.get(id) || new Set()).size;
    const cCount = (childrenMap.get(id) || new Set()).size;
    const expP = document.getElementById("sb-exp-parents");
    const expS = document.getElementById("sb-exp-spouses");
    const expC = document.getElementById("sb-exp-children");
    expP.disabled = pCount === 0;
    expS.disabled = sCount === 0;
    expC.disabled = cCount === 0;
    expP.textContent = pCount ? `↑ Parents (${pCount})` : "↑ Parents";
    expS.textContent = sCount ? `♥ Spouse (${sCount})` : "♥ Spouse";
    expC.textContent = cCount ? `↓ Children (${cCount})` : "↓ Children";

    const badges = document.getElementById("sb-badges");
    badges.innerHTML = "";
    if (person.deceased) {
      badges.innerHTML += `<span class="ft-pill ft-pill-dark">Deceased</span>`;
    } else if (person.missing) {
      badges.innerHTML += `<span class="ft-pill ft-pill-amber">Placeholder</span>`;
    } else {
      badges.innerHTML += `<span class="ft-pill ft-pill-green">Living</span>`;
    }

    document
      .getElementById("sb-missing-note")
      .classList.toggle("d-none", !person.missing);
    document.getElementById("sb-sex").textContent =
      person.sex === "M"
        ? "Male"
        : person.sex === "F"
          ? "Female"
          : person.sex === "X"
            ? "Non-binary"
            : "Unknown";
    document.getElementById("sb-birth").textContent = person.birth || "—";
    document.getElementById("sb-age").textContent = person.age || "—";
    document.getElementById("sb-status").textContent = person.missing
      ? "Unknown"
      : person.deceased
        ? "Deceased"
        : "Living";
    document.getElementById("sb-married").textContent = person.missing
      ? "Unknown"
      : person.married
        ? "Married"
        : "Single / Unrecorded";

    const fams = Array.from(familiesMap.get(id) || []);
    document.getElementById("sb-families").textContent = fams.length
      ? fams.join(", ")
      : "None";

    const parents = Array.from(parentsMap.get(id) || [])
      .map((pid) => nodeMap.get(pid))
      .filter(Boolean);
    const spouses = Array.from(spousesMap.get(id) || [])
      .map((sid) => nodeMap.get(sid))
      .filter(Boolean);
    const children = Array.from(childrenMap.get(id) || [])
      .map((cid) => nodeMap.get(cid))
      .filter(Boolean);

    function fillList(listEl, items, emptyText) {
      listEl.innerHTML = "";
      if (!items.length) {
        listEl.innerHTML = `<li class="ft-empty">${emptyText}</li>`;
        return;
      }
      items.forEach((item) => {
        const li = document.createElement("li");
        li.className = "ft-list-item";
        li.innerHTML = `
            <span class="ft-list-name">${item.missing ? item.id : item.name}</span>
            <span class="ft-list-id">${item.id}</span>
          `;
        li.addEventListener("click", () => {
          visibleIds.add(item.id);
          renderTree(false);
          openProfile(item.id);
        });
        listEl.appendChild(li);
      });
    }

    fillList(
      document.getElementById("sb-parents"),
      parents,
      "No recorded parents",
    );
    fillList(
      document.getElementById("sb-spouses"),
      spouses,
      "No recorded spouses",
    );
    fillList(
      document.getElementById("sb-children"),
      children,
      "No recorded children",
    );
  }

  document
    .getElementById("sb-make-starter-btn")
    .addEventListener("click", () => {
      if (currentSidebarId) setStarter(currentSidebarId, true);
    });
  document.getElementById("sb-exp-parents").addEventListener("click", () => {
    if (currentSidebarId) {
      visibleIds.add(currentSidebarId);
      expandGroup(currentSidebarId, "parents");
    }
  });
  document.getElementById("sb-exp-spouses").addEventListener("click", () => {
    if (currentSidebarId) {
      visibleIds.add(currentSidebarId);
      expandGroup(currentSidebarId, "spouses");
    }
  });
  document.getElementById("sb-exp-children").addEventListener("click", () => {
    if (currentSidebarId) {
      visibleIds.add(currentSidebarId);
      expandGroup(currentSidebarId, "children");
    }
  });
  function closeProfileSidebar() {
    sidebar.classList.add("sidebar-hidden");
    applySidebarMode();
    if (pinnedGlowId) {
      pinnedGlowId = null;
      applyHoverGlow(null);
    }
  }
  document
    .getElementById("close-sidebar-btn")
    .addEventListener("click", closeProfileSidebar);

  // Escape closes the overlay profile sidebar.
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && !sidebar.classList.contains("sidebar-hidden")) {
      closeProfileSidebar();
    }
  });

  // Initial render
  renderTree(false);
  fitToScreen(false);

  window.addEventListener("resize", () => fitToScreen(false));
});
