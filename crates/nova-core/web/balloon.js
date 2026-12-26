export function balloonPath(width, height, tail = true) {
  const w = Math.max(50, Math.round(width));
  const h = Math.max(30, Math.round(height));
  const bottom = tail ? `H 66 L 20 ${h + 36} L 38 ${h - 3} H 8` : 'H 8';
  return `M 8 3 H ${w - 8} V 8 H ${w - 3} V ${h - 8} H ${w - 8} ` +
    `V ${h - 3} ${bottom} V ${h - 8} H 3 V 8 H 8 Z`;
}
