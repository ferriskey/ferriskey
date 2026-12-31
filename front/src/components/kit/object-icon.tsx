import { cn } from '@/lib/utils'
import { OBJECT_ICON_LAYERS, type ObjectKind } from './object-icon-layers'

export function ObjectIcon({
  kind,
  size = 'md',
  className,
}: {
  kind: ObjectKind
  size?: 'md' | 'xl'
  className?: string
}) {
  return (
    <span
      aria-hidden
      className={cn(
        'grid shrink-0 place-items-center rounded-md',
        size === 'md' && 'size-[34px] bg-fk-tile dark:bg-fk-raised',
        size === 'xl' &&
          'size-14 -rotate-[5deg] bg-fk-surface shadow-[0_1px_0_var(--color-fk-line),0_8px_18px_rgb(22_24_29/0.07)] sm:size-[72px]',
        className
      )}
    >
      <svg
        viewBox='0 0 12 12'
        shapeRendering='crispEdges'
        className={size === 'md' ? 'size-5' : 'size-9 sm:size-12'}
      >
        {OBJECT_ICON_LAYERS[kind].map((layer) => (
          <path key={layer.fill} fill={layer.fill} d={layer.d} />
        ))}
      </svg>
    </span>
  )
}
